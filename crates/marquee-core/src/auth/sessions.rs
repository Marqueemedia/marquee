use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait,
    QueryFilter, QuerySelect, Set,
};

use marquee_db::entities::{roles, sessions, user_roles, users};
use marquee_domain::{SessionId, UserId, permissions::ROLE_ADMIN};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::{CoreError, is_unique_violation};

use super::{
    AuditContext, AuthPrincipal, AuthService, CachedSession, load_principal_conn,
    normalize_and_validate_email, record_audit_tx, validate_username,
};

// Valid 32-byte Argon2id dummy hash used to equalize work when a username does not exist.
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRmb3J0aW1pbmc$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

const SESSION_LIFETIME_DAYS: i64 = 30;

impl AuthService {
    async fn record_login_failed(
        &self,
        user_id: Option<&str>,
        provider: &str,
        ip: Option<&str>,
        ua: Option<&str>,
    ) {
        let user_id = user_id.map(str::to_string);
        let provider = provider.to_string();
        let ip = ip.map(str::to_string);
        let ua = ua.map(str::to_string);
        let _ = self
            .db
            .write_tx(|tx| {
                let user_id = user_id.clone();
                let provider = provider.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        user_id.as_deref(),
                        "auth.login_failed",
                        Some(&provider),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await
                })
            })
            .await;
    }

    pub async fn is_initialized(&self) -> Result<bool, CoreError> {
        let count = users::Entity::find().count(self.db.read().conn()).await?;
        Ok(count > 0)
    }

    pub async fn initial_setup(
        &self,
        req: super::SetupRequest,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let username = validate_username(&req.username, "username")?;
        let email = normalize_and_validate_email(req.email.as_deref(), "email")?;
        let pw_hash = self.hash_password_for_user(&req.password).await?;

        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let session_id = SessionId::new_v4();
        let user_id = UserId::new_v7();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let expires_at = (now + chrono::Duration::days(SESSION_LIFETIME_DAYS)).fixed_offset();

        let principal = self
            .db
            .write_tx(|tx| {
                let username = username.clone();
                let email = email.clone();
                let pw_hash = pw_hash.clone();
                let token_hash = token_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    let mut admin_query =
                        roles::Entity::find().filter(roles::Column::Name.eq(ROLE_ADMIN));
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        admin_query = admin_query.lock_exclusive();
                    }
                    let admin_role = admin_query.one(tx).await?.ok_or_else(|| {
                        CoreError::Internal(anyhow::anyhow!("Built-in Admin role not seeded"))
                    })?;

                    if users::Entity::find().count(tx).await? > 0 {
                        return Err(CoreError::Conflict(
                            "Initial setup has already been completed".to_string(),
                        ));
                    }

                    let user = users::ActiveModel {
                        id: Set(user_id.to_string()),
                        username: Set(username),
                        email: Set(email),
                        password_hash: Set(Some(pw_hash)),
                        disabled: Set(false),
                        preferences_json: Set("{}".to_string()),
                        created_at: Set(now_fixed),
                        updated_at: Set(now_fixed),
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Username or email already exists".to_string())
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    user_roles::ActiveModel {
                        user_id: Set(user.id.clone()),
                        role_id: Set(admin_role.id),
                        source: Set("local".to_string()),
                    }
                    .insert(tx)
                    .await?;

                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(user.id.clone()),
                        token_hash: Set(token_hash),
                        user_agent: Set(ua.clone()),
                        ip_address: Set(ip.clone()),
                        expires_at: Set(expires_at),
                        created_at: Set(now_fixed),
                    }
                    .insert(tx)
                    .await?;

                    record_audit_tx(
                        tx,
                        Some(&user.id),
                        "auth.setup",
                        Some("local"),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;

                    load_principal_conn(tx, &user).await
                })
            })
            .await?;

        self.sessions
            .cache
            .insert(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at: expires_at.with_timezone(&Utc),
                },
            )
            .await;

        Ok((principal, raw_token))
    }

    pub async fn login_local(
        &self,
        username: &str,
        password: &str,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        self.login_local_with_ttl(username, password, ip, ua, None)
            .await
    }

    pub async fn login_local_with_ttl(
        &self,
        username: &str,
        password: &str,
        ip: Option<String>,
        ua: Option<String>,
        ttl_days: Option<i64>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let trimmed = username.trim();
        let found = users::Entity::find()
            .filter(users::Column::Username.eq(trimmed))
            .one(self.db.read().conn())
            .await?;

        let Some(user) = found else {
            let _ = self
                .verify_password_offloaded(password, DUMMY_PASSWORD_HASH)
                .await;
            self.record_login_failed(None, "local", ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        let Some(ref pw_hash) = user.password_hash else {
            let _ = self
                .verify_password_offloaded(password, DUMMY_PASSWORD_HASH)
                .await;
            self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        if !self.verify_password_offloaded(password, pw_hash).await? {
            self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        }

        if user.disabled {
            self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        }

        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let session_id = SessionId::new_v4();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lifetime_days = ttl_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = (now + chrono::Duration::days(lifetime_days)).fixed_offset();

        let principal = self
            .db
            .write_tx(|tx| {
                let user_id = user.id.clone();
                let expected_hash = pw_hash.clone();
                let token_hash = token_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    let mut user_query = users::Entity::find_by_id(&user_id);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        user_query = user_query.lock_exclusive();
                    }
                    let Some(fresh_user) = user_query.one(tx).await? else {
                        return Err(CoreError::Unauthorized(
                            "Invalid username or password".to_string(),
                        ));
                    };
                    if fresh_user.disabled
                        || fresh_user.password_hash.as_deref() != Some(expected_hash.as_str())
                    {
                        return Err(CoreError::Unauthorized(
                            "Invalid username or password".to_string(),
                        ));
                    }

                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(fresh_user.id.clone()),
                        token_hash: Set(token_hash),
                        user_agent: Set(ua.clone()),
                        ip_address: Set(ip.clone()),
                        expires_at: Set(expires_at),
                        created_at: Set(now_fixed),
                    }
                    .insert(tx)
                    .await?;

                    record_audit_tx(
                        tx,
                        Some(&fresh_user.id),
                        "auth.login",
                        Some("local"),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;

                    load_principal_conn(tx, &fresh_user).await
                })
            })
            .await?;

        self.sessions
            .cache
            .insert(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at: expires_at.with_timezone(&Utc),
                },
            )
            .await;

        Ok((principal, raw_token))
    }

    pub async fn logout(&self, raw_token: &str) -> Result<(), CoreError> {
        self.logout_with_audit(raw_token, AuditContext::default())
            .await
    }

    pub async fn logout_with_audit(
        &self,
        raw_token: &str,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        if raw_token.trim().is_empty() {
            return Ok(());
        }
        let token_hash = sha256_hex(raw_token);
        let hash_clone = token_hash.clone();
        self.db
            .write_tx(|tx| {
                let h = hash_clone.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    if let Some(sess) = sessions::Entity::find()
                        .filter(sessions::Column::TokenHash.eq(&h))
                        .one(tx)
                        .await?
                    {
                        let uid = sess.user_id.clone();
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.logout",
                            None,
                            audit.ip_address.as_deref(),
                            audit.user_agent.as_deref(),
                            None,
                        )
                        .await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.sessions.invalidate(&token_hash).await;
        Ok(())
    }

    pub async fn change_password(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        keep_session_token: Option<&str>,
        audit: AuditContext,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let existing = users::Entity::find_by_id(&uid_str)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;

        if existing.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        if let Some(ref existing_hash) = existing.password_hash {
            let cur = current_password.unwrap_or("");
            if cur.is_empty() || !self.verify_password_offloaded(cur, existing_hash).await? {
                let _ = self
                    .record_audit(
                        Some(user_id),
                        "auth.password_change_failed",
                        Some("local"),
                        audit,
                        None,
                    )
                    .await;
                return Err(CoreError::Unauthorized(
                    "Current password is incorrect".to_string(),
                ));
            }
        }

        let verified_hash = existing.password_hash.clone();
        let new_hash = self.hash_password_for_user(new_password).await?;
        let keep_hash = keep_session_token.map(sha256_hex);
        let now = Utc::now().fixed_offset();

        let revoked_hashes = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let verified_hash = verified_hash.clone();
                let new_hash = new_hash.clone();
                let keep_hash = keep_hash.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let mut user_query = users::Entity::find_by_id(&uid_str);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        user_query = user_query.lock_exclusive();
                    }
                    let row = user_query
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;
                    if row.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    if row.password_hash != verified_hash {
                        return Err(CoreError::Unauthorized(
                            "Password changed concurrently; please retry".to_string(),
                        ));
                    }
                    let mut am: users::ActiveModel = row.into();
                    am.password_hash = Set(Some(new_hash));
                    am.updated_at = Set(now);
                    am.update(tx).await?;

                    let mut sess_q =
                        sessions::Entity::find().filter(sessions::Column::UserId.eq(&uid_str));
                    if let Some(ref kh) = keep_hash {
                        sess_q = sess_q.filter(sessions::Column::TokenHash.ne(kh));
                    }
                    let others = sess_q.all(tx).await?;
                    let hashes: Vec<String> = others.iter().map(|s| s.token_hash.clone()).collect();
                    let ids: Vec<String> = others.into_iter().map(|s| s.id).collect();
                    if !ids.is_empty() {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid_str),
                        "auth.password_changed",
                        Some("local"),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        None,
                    )
                    .await?;

                    Ok::<Vec<String>, CoreError>(hashes)
                })
            })
            .await?;

        for h in &revoked_hashes {
            self.sessions.invalidate(h).await;
        }
        Ok(())
    }

    pub async fn authenticate_session(&self, raw_token: &str) -> Result<AuthPrincipal, CoreError> {
        if raw_token.trim().is_empty() {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        }
        let token_hash = sha256_hex(raw_token);
        let now = Utc::now();

        if let Some(cached) = self.sessions.cache.get(&token_hash).await {
            if cached.expires_at > now {
                return Ok(cached.principal);
            }
            self.sessions.invalidate(&token_hash).await;
        }

        let before_epoch = self.sessions.epoch();

        let Some(sess) = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(&token_hash))
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        };

        let expires_at = sess.expires_at.with_timezone(&Utc);
        if expires_at <= now {
            return Err(CoreError::Unauthorized("Session expired".to_string()));
        }

        let Some(user) = users::Entity::find_by_id(&sess.user_id)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized(
                "Session user not found".to_string(),
            ));
        };

        if user.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        let principal = load_principal_conn(self.db.read().conn(), &user).await?;
        if self.sessions.epoch() == before_epoch {
            self.sessions
                .cache
                .insert(
                    token_hash,
                    CachedSession {
                        principal: principal.clone(),
                        expires_at,
                    },
                )
                .await;
        }

        Ok(principal)
    }

    pub async fn cleanup_expired_sessions(&self) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let affected = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = sessions::Entity::delete_many()
                        .filter(sessions::Column::ExpiresAt.lte(now))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        Ok(affected)
    }

    /// Issue a new session for an already-authenticated user (e.g. OIDC, Plex, Jellyfin, Forward-Auth).
    pub async fn issue_session_for_user(
        &self,
        user_id: UserId,
        provider: &str,
        ip: Option<String>,
        ua: Option<String>,
        lifetime_days: Option<i64>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let session_id = SessionId::new_v4();
        let now = Utc::now();
        let days = lifetime_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = now + chrono::Duration::days(days);
        let provider_owned = provider.to_string();
        let uid_str = user_id.to_string();

        let result = self
            .db
            .write_tx(|tx| {
                let token_hash = token_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                let provider = provider_owned.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let mut user_query = users::Entity::find_by_id(&uid_str);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        user_query = user_query.lock_exclusive();
                    }
                    let user = user_query
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user.disabled {
                        return Ok::<Option<AuthPrincipal>, CoreError>(None);
                    }
                    let principal = load_principal_conn(tx, &user).await?;
                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(user.id.clone()),
                        token_hash: Set(token_hash),
                        ip_address: Set(ip.clone()),
                        user_agent: Set(ua.clone()),
                        expires_at: Set(expires_at.fixed_offset()),
                        created_at: Set(now.fixed_offset()),
                    }
                    .insert(tx)
                    .await?;
                    record_audit_tx(
                        tx,
                        Some(&user.id),
                        "auth.login",
                        Some(&provider),
                        ip.as_deref(),
                        ua.as_deref(),
                        None,
                    )
                    .await?;
                    Ok(Some(principal))
                })
            })
            .await?;

        let Some(principal) = result else {
            self.record_login_failed(Some(&uid_str), provider, ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized("Account is disabled".to_string()));
        };

        self.sessions
            .cache
            .insert(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at,
                },
            )
            .await;

        Ok((principal, raw_token))
    }

    /// CLI / out-of-band password recovery for an Admin account.
    /// Verifies the target user holds the `Admin` role, resets their password, re-enables the
    /// account, revokes all active DB and cached sessions, and writes a security audit event.
    pub async fn recover_admin_password(
        &self,
        username: &str,
        new_password: &str,
    ) -> Result<UserId, CoreError> {
        let pw_hash = self.hash_password_for_user(new_password).await?;
        let uname = username.trim().to_string();
        if uname.is_empty() {
            return Err(CoreError::validation(
                "Username is required",
                Some("username"),
            ));
        }
        let now = Utc::now().fixed_offset();

        let uid = self
            .db
            .write_tx(|tx| {
                let uname = uname.clone();
                let pw_hash = pw_hash.clone();
                Box::pin(async move {
                    let user = users::Entity::find()
                        .filter(users::Column::Username.eq(&uname))
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User '{uname}' not found")))?;
                    let uid: UserId = user.id.parse().map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Invalid user UUID: {e}"))
                    })?;

                    let admin_role = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .one(tx)
                        .await?;
                    let is_admin = match admin_role {
                        Some(role) => user_roles::Entity::find()
                            .filter(user_roles::Column::UserId.eq(&user.id))
                            .filter(user_roles::Column::RoleId.eq(role.id))
                            .one(tx)
                            .await?
                            .is_some(),
                        None => false,
                    };
                    if !is_admin {
                        return Err(CoreError::Forbidden(format!(
                            "User '{uname}' does not hold the {ROLE_ADMIN} role"
                        )));
                    }

                    let mut am: users::ActiveModel = user.into();
                    am.password_hash = Set(Some(pw_hash));
                    am.disabled = Set(false);
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    // Revoke all persisted sessions for this user in the database.
                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(uid.to_string()))
                        .exec(tx)
                        .await?;
                    record_audit_tx(
                        tx,
                        Some(&uid.to_string()),
                        "auth.admin_recovery",
                        Some("cli"),
                        None,
                        None,
                        Some(serde_json::json!({ "username": uname })),
                    )
                    .await?;
                    Ok::<UserId, CoreError>(uid)
                })
            })
            .await?;

        self.sessions.invalidate_user(uid).await;
        Ok(uid)
    }
}
