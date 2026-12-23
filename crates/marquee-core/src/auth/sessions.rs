//! Session issuance, verification, password change/recovery, and expiry housekeeping.
//!
//! Owns interactive session lifecycle (`initial_setup`, `login_local_with_ttl`,
//! `issue_session_for_user`, `authenticate_session`, `logout`, `change_password`,
//! `recover_admin_password`, and `cleanup_expired_sessions`).
//! Does *not* own API key auth (`api_keys.rs`) or external IdP flows (`external_auth/`).
//! Invariants: snapshots `SessionStore::epoch()` before DB writes/reads so revoked sessions
//! can never race into the cache; records `auth_provider` + `auth_subject` for continuous
//! Forward-Auth verification; re-enables `local_auth_enabled` and revokes API keys on CLI recovery.

use std::collections::BTreeSet;

use marquee_db::PgLockExt;
use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait,
    QueryFilter, Set,
    sea_query::{Expr, ExprTrait, Func},
};

use marquee_db::entities::{api_keys, roles, sessions, settings, user_roles, users};
use marquee_domain::{SessionId, UserId, permissions::ROLE_ADMIN};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::{CoreError, is_unique_violation};
use crate::settings::CONFIG_KEY_AUTH;

use super::{
    AuditContext, AuthMethod, AuthPrincipal, AuthService, CachedSession, load_auth_login_policy_tx,
    load_principal_conn, normalize_and_validate_email, record_audit_tx, validate_username,
};

// Valid 32-byte Argon2id dummy hash used to equalize work when a username does not exist.
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRmb3J0aW1pbmc$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

const SESSION_LIFETIME_DAYS: i64 = 30;

/// Case-insensitive Unicode-safe user lookup by username.
///
/// Uses the indexed `LOWER(username)` query on the common ASCII fast path and on PostgreSQL
/// (whose `LOWER()` is Unicode-aware). On SQLite, `LOWER()` only folds ASCII A–Z, so non-ASCII
/// lookups fall back to an exact Unicode `.to_lowercase()` scan when the indexed query misses.
pub(crate) async fn find_user_by_username_ci<C: ConnectionTrait>(
    conn: &C,
    username: &str,
) -> Result<Option<users::Model>, CoreError> {
    let trimmed = username.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower_unicode = trimmed.to_lowercase();
    if let Some(u) = users::Entity::find()
        .filter(
            Expr::expr(Func::lower(Expr::col(users::Column::Username))).eq(lower_unicode.clone()),
        )
        .one(conn)
        .await?
        && u.username.to_lowercase() == lower_unicode
    {
        return Ok(Some(u));
    }
    if trimmed.is_ascii() {
        return Ok(None);
    }
    let all = users::Entity::find().all(conn).await?;
    Ok(all
        .into_iter()
        .find(|u| u.username.to_lowercase() == lower_unicode))
}

fn non_empty_password_hash(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|h| !h.is_empty())
}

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
        self.initial_setup_with_ttl(req, ip, ua, None).await
    }

    pub async fn initial_setup_with_ttl(
        &self,
        req: super::SetupRequest,
        ip: Option<String>,
        ua: Option<String>,
        ttl_days: Option<i64>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        // Reject already-initialized requests before spending Argon2id CPU work (IAM-09).
        if self.is_initialized().await? {
            return Err(CoreError::Conflict(
                "Initial setup has already been completed".to_string(),
            ));
        }

        let username = validate_username(&req.username, "username")?;
        let email = normalize_and_validate_email(req.email.as_deref(), "email")?;
        let pw_hash = self.hash_password_for_user(&req.password).await?;

        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let session_id = SessionId::new_v4();
        let user_id = UserId::new_v7();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lifetime_days = ttl_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = (now + chrono::Duration::days(lifetime_days)).fixed_offset();
        let before_epoch = self.sessions.epoch();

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
                    let admin_role = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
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
                        token_hash: Set(token_hash.clone()),
                        user_agent: Set(ua.clone()),
                        ip_address: Set(ip.clone()),
                        auth_provider: Set(Some("local".to_string())),
                        auth_subject: Set(None),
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

                    let mut principal = load_principal_conn(tx, &user).await?;
                    principal.session_token_hash = Some(token_hash);
                    principal.session_provider = Some("local".to_string());
                    principal.credential_expires_at = Some(expires_at.with_timezone(&Utc));
                    principal.auth_epoch = before_epoch;
                    Ok(principal)
                })
            })
            .await?;

        self.sessions
            .insert_if_epoch(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at: expires_at.with_timezone(&Utc),
                },
                before_epoch,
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
        self.login_local_with_options(username, password, ip, ua, ttl_days, None)
            .await
    }

    pub async fn login_local_with_options(
        &self,
        username: &str,
        password: &str,
        ip: Option<String>,
        ua: Option<String>,
        ttl_days: Option<i64>,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let found = find_user_by_username_ci(self.db.read().conn(), username).await?;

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

        let Some(pw_hash) = non_empty_password_hash(user.password_hash.as_deref()) else {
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
        let prev_hash = previous_session_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(sha256_hex);
        let session_id = SessionId::new_v4();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lifetime_days = ttl_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = (now + chrono::Duration::days(lifetime_days)).fixed_offset();
        let before_epoch = self.sessions.epoch();

        let (principal, deleted_prev) = self
            .db
            .write_tx(|tx| {
                let user_id = user.id.clone();
                let expected_hash = user.password_hash.clone();
                let token_hash = token_hash.clone();
                let prev_hash = prev_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    let Some(fresh_user) = users::Entity::find_by_id(&user_id)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::Unauthorized(
                            "Invalid username or password".to_string(),
                        ));
                    };
                    if fresh_user.disabled || fresh_user.password_hash != expected_hash {
                        return Err(CoreError::Unauthorized(
                            "Invalid username or password".to_string(),
                        ));
                    }

                    let mut deleted_prev = false;
                    if let Some(ref ph) = prev_hash {
                        let res = sessions::Entity::delete_many()
                            .filter(sessions::Column::TokenHash.eq(ph))
                            .exec(tx)
                            .await?;
                        deleted_prev = res.rows_affected > 0;
                    }

                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(fresh_user.id.clone()),
                        token_hash: Set(token_hash.clone()),
                        user_agent: Set(ua.clone()),
                        ip_address: Set(ip.clone()),
                        auth_provider: Set(Some("local".to_string())),
                        auth_subject: Set(None),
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

                    let mut principal = load_principal_conn(tx, &fresh_user).await?;
                    principal.session_token_hash = Some(token_hash);
                    principal.session_provider = Some("local".to_string());
                    principal.credential_expires_at = Some(expires_at.with_timezone(&Utc));
                    Ok((principal, deleted_prev))
                })
            })
            .await?;

        let expected_epoch = if deleted_prev {
            if let Some(ref ph) = prev_hash {
                self.sessions.invalidate(ph).await;
            }
            before_epoch + 1
        } else {
            before_epoch
        };
        let mut principal = principal;
        principal.auth_epoch = expected_epoch;
        self.sessions
            .insert_if_epoch(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at: expires_at.with_timezone(&Utc),
                },
                expected_epoch,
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
        // Fast read-only pre-check prevents unauthenticated spam cookies from acquiring the
        // SQLite write lock or bumping the global session invalidation epoch (IAM-09).
        let exists = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(&token_hash))
            .one(self.db.read().conn())
            .await?
            .is_some();
        if !exists {
            return Ok(());
        }

        let hash_clone = token_hash.clone();
        let deleted = self
            .db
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
                            sess.auth_provider.as_deref(),
                            audit.ip_address.as_deref(),
                            audit.user_agent.as_deref(),
                            None,
                        )
                        .await?;
                        return Ok::<bool, CoreError>(true);
                    }
                    Ok(false)
                })
            })
            .await?;
        if deleted {
            self.sessions.invalidate(&token_hash).await;
        }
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
        let _ = self
            .change_password_internal(
                user_id,
                current_password,
                new_password,
                keep_session_token,
                false,
                None,
                audit,
            )
            .await?;
        Ok(())
    }

    /// Changes a user's password, revokes all other sessions, and (when `current_session_token`
    /// is supplied) rotates the caller's session token so any previously stolen cookie is also
    /// invalidated (IAM-10).
    pub async fn change_password_and_rotate(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        current_session_token: Option<&str>,
        lifetime_days: Option<i64>,
        audit: AuditContext,
    ) -> Result<Option<String>, CoreError> {
        self.change_password_internal(
            user_id,
            current_password,
            new_password,
            current_session_token,
            true,
            lifetime_days,
            audit,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn change_password_internal(
        &self,
        user_id: UserId,
        current_password: Option<&str>,
        new_password: &str,
        keep_session_token: Option<&str>,
        rotate_current_session: bool,
        lifetime_days: Option<i64>,
        audit: AuditContext,
    ) -> Result<Option<String>, CoreError> {
        let uid_str = user_id.to_string();
        let existing = users::Entity::find_by_id(&uid_str)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;

        if existing.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        if let Some(existing_hash) = non_empty_password_hash(existing.password_hash.as_deref()) {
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
        } else {
            // Passwordless SSO users may only create a local password when local auth is enabled.
            let policy = load_auth_login_policy_tx(self.db.read().conn()).await?;
            if !policy.local_auth_enabled {
                return Err(CoreError::Forbidden(
                    "Local password authentication is disabled".to_string(),
                ));
            }
        }

        let verified_hash = existing.password_hash.clone();
        let new_hash = self.hash_password_for_user(new_password).await?;
        let keep_hash = keep_session_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(sha256_hex);
        let rotated_raw = if rotate_current_session && keep_hash.is_some() {
            Some(generate_opaque_token())
        } else {
            None
        };
        let rotated_hash = rotated_raw.as_deref().map(sha256_hex);
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let new_expires = (now
            + chrono::Duration::days(lifetime_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365)))
        .fixed_offset();
        let before_epoch = self.sessions.epoch();

        let (revoked_hashes, rotated_cache_entry) = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let verified_hash = verified_hash.clone();
                let new_hash = new_hash.clone();
                let keep_hash = keep_hash.clone();
                let rotated_hash = rotated_hash.clone();
                let audit = audit.clone();
                Box::pin(async move {
                    let row = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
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
                    if non_empty_password_hash(row.password_hash.as_deref()).is_none() {
                        let policy = load_auth_login_policy_tx(tx).await?;
                        if !policy.local_auth_enabled {
                            return Err(CoreError::Forbidden(
                                "Local password authentication is disabled".to_string(),
                            ));
                        }
                    }

                    let mut am: users::ActiveModel = row.into();
                    am.password_hash = Set(Some(new_hash));
                    am.updated_at = Set(now_fixed);
                    let saved_user = am.update(tx).await?;

                    let all_sessions = sessions::Entity::find()
                        .filter(sessions::Column::UserId.eq(&uid_str))
                        .all(tx)
                        .await?;

                    let mut revoke_ids = Vec::new();
                    let mut revoke_hashes = Vec::new();
                    let mut current_meta: Option<(Option<String>, Option<String>)> = None;

                    for sess in all_sessions {
                        let is_kept = keep_hash.as_deref() == Some(sess.token_hash.as_str());
                        if is_kept && !rotate_current_session {
                            continue;
                        }
                        if is_kept {
                            current_meta = Some((sess.auth_provider.clone(), sess.auth_subject.clone()));
                        }
                        revoke_hashes.push(sess.token_hash);
                        revoke_ids.push(sess.id);
                    }

                    if !revoke_ids.is_empty() {
                        sessions::Entity::delete_many()
                            .filter(sessions::Column::Id.is_in(revoke_ids))
                            .exec(tx)
                            .await?;
                    }

                    let rotated_entry = if let Some(ref rh) = rotated_hash {
                        let Some((auth_provider, auth_subject)) = current_meta else {
                            return Err(CoreError::Unauthorized(
                                "Current session is no longer valid; please sign in again"
                                    .to_string(),
                            ));
                        };
                        sessions::ActiveModel {
                            id: Set(SessionId::new_v4().to_string()),
                            user_id: Set(uid_str.clone()),
                            token_hash: Set(rh.clone()),
                            user_agent: Set(audit.user_agent.clone()),
                            ip_address: Set(audit.ip_address.clone()),
                            auth_provider: Set(auth_provider.clone()),
                            auth_subject: Set(auth_subject.clone()),
                            expires_at: Set(new_expires),
                            created_at: Set(now_fixed),
                        }
                        .insert(tx)
                        .await?;
                        let mut principal = load_principal_conn(tx, &saved_user).await?;
                        principal.session_token_hash = Some(rh.clone());
                        principal.session_provider = auth_provider;
                        principal.session_subject = auth_subject;
                        Some((rh.clone(), principal))
                    } else {
                        None
                    };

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

                    Ok::<_, CoreError>((revoke_hashes, rotated_entry))
                })
            })
            .await?;

        for h in &revoked_hashes {
            self.sessions.invalidate(h).await;
        }
        let expected_epoch = before_epoch + revoked_hashes.len() as u64;
        if let Some((rh, mut principal)) = rotated_cache_entry {
            principal.credential_expires_at = Some(new_expires.with_timezone(&Utc));
            principal.auth_epoch = expected_epoch;
            self.sessions
                .insert_if_epoch(
                    rh,
                    CachedSession {
                        principal,
                        expires_at: new_expires.with_timezone(&Utc),
                    },
                    expected_epoch,
                )
                .await;
        }
        Ok(rotated_raw)
    }

    pub async fn authenticate_session(&self, raw_token: &str) -> Result<AuthPrincipal, CoreError> {
        if raw_token.trim().is_empty() {
            return Err(CoreError::Unauthorized(
                "Invalid or expired session".to_string(),
            ));
        }
        let token_hash = sha256_hex(raw_token);
        let now = Utc::now();

        let cache_epoch = self.sessions.epoch();
        if let Some(cached) = self.sessions.cache.get(&token_hash).await {
            if cached.expires_at > now {
                let mut principal = cached.principal;
                principal.credential_expires_at = Some(cached.expires_at);
                principal.auth_epoch = cache_epoch;
                return Ok(principal);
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

        let mut principal = load_principal_conn(self.db.read().conn(), &user).await?;
        principal.session_token_hash = Some(token_hash.clone());
        principal.session_provider = sess.auth_provider;
        principal.session_subject = sess.auth_subject;
        principal.credential_expires_at = Some(expires_at);
        principal.auth_epoch = before_epoch;

        self.sessions
            .insert_if_epoch(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at,
                },
                before_epoch,
            )
            .await;

        Ok(principal)
    }

    /// Re-verifies on `ReadDb` that an already-authenticated principal (session or API key)
    /// has not been revoked, expired, disabled, or had its permissions reduced. Used by SSE
    /// `/api/v1/events` when `SessionStore::epoch()` advances between auth and stream subscribe.
    pub async fn is_principal_still_valid(
        &self,
        principal: &AuthPrincipal,
    ) -> Result<bool, CoreError> {
        let conn = self.db.read().conn();
        let now = Utc::now();
        let uid_str = principal.user_id.to_string();
        let Some(user) = users::Entity::find_by_id(&uid_str).one(conn).await? else {
            return Ok(false);
        };
        if user.disabled {
            return Ok(false);
        }
        let mut live = load_principal_conn(conn, &user).await?;

        match principal.auth_method {
            AuthMethod::Session => {
                let Some(ref hash) = principal.session_token_hash else {
                    return Ok(false);
                };
                let Some(sess) = sessions::Entity::find()
                    .filter(sessions::Column::TokenHash.eq(hash))
                    .filter(sessions::Column::UserId.eq(&uid_str))
                    .one(conn)
                    .await?
                else {
                    return Ok(false);
                };
                if sess.expires_at.with_timezone(&Utc) <= now {
                    return Ok(false);
                }
            }
            AuthMethod::ApiKey { .. } => {
                let Some(key_id) = principal.api_key_id else {
                    return Ok(false);
                };
                let Some(key_row) = api_keys::Entity::find_by_id(key_id.as_i64())
                    .filter(api_keys::Column::UserId.eq(&uid_str))
                    .one(conn)
                    .await?
                else {
                    return Ok(false);
                };
                if let Some(exp) = key_row.expires_at
                    && exp.with_timezone(&Utc) <= now
                {
                    return Ok(false);
                }
                if let Some(scopes_raw) = key_row.scopes_json.as_deref() {
                    let Ok(scopes) = serde_json::from_str::<Vec<String>>(scopes_raw) else {
                        return Ok(false);
                    };
                    let allowed: BTreeSet<String> = scopes.into_iter().collect();
                    live.permissions.retain(|p| allowed.contains(p));
                }
            }
        }

        // Fail closed if any permission held at auth time is no longer granted.
        Ok(principal
            .permissions
            .iter()
            .all(|p| live.permissions.contains(p)))
    }

    /// Revokes all persisted interactive sessions issued by `provider` (e.g. `"forward_auth"`)
    /// inside a write transaction and broadcasts a full cache/SSE invalidation.
    pub async fn revoke_sessions_by_provider(&self, provider: &str) -> Result<u64, CoreError> {
        let provider_owned = provider.trim().to_string();
        if provider_owned.is_empty() {
            return Ok(0);
        }
        let deleted = self
            .db
            .write_tx(|tx| {
                let provider_owned = provider_owned.clone();
                Box::pin(async move {
                    let res = sessions::Entity::delete_many()
                        .filter(sessions::Column::AuthProvider.eq(provider_owned))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        self.sessions.invalidate_all().await;
        Ok(deleted)
    }

    /// Purges expired interactive sessions and expired personal API keys (IAM-13),
    /// broadcasting revocation signals so live SSE streams opened with expired credentials close.
    pub async fn cleanup_expired_sessions(&self) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let (affected, expired_session_hashes, expired_keys) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let expired_sessions = sessions::Entity::find()
                        .filter(sessions::Column::ExpiresAt.lte(now))
                        .all(tx)
                        .await?;
                    let session_hashes: Vec<String> = expired_sessions
                        .into_iter()
                        .map(|s| s.token_hash)
                        .collect();

                    let expired_key_rows = api_keys::Entity::find()
                        .filter(api_keys::Column::ExpiresAt.lte(now))
                        .all(tx)
                        .await?;
                    let expired_key_meta: Vec<(marquee_domain::ApiKeyId, UserId)> =
                        expired_key_rows
                            .into_iter()
                            .filter_map(|k| {
                                k.user_id
                                    .parse::<UserId>()
                                    .ok()
                                    .map(|uid| (marquee_domain::ApiKeyId::new(k.id), uid))
                            })
                            .collect();

                    let sess_res = sessions::Entity::delete_many()
                        .filter(sessions::Column::ExpiresAt.lte(now))
                        .exec(tx)
                        .await?;
                    let key_res = api_keys::Entity::delete_many()
                        .filter(api_keys::Column::ExpiresAt.lte(now))
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>((
                        sess_res.rows_affected + key_res.rows_affected,
                        session_hashes,
                        expired_key_meta,
                    ))
                })
            })
            .await?;
        for hash in expired_session_hashes {
            self.sessions.invalidate(&hash).await;
        }
        for (kid, uid) in expired_keys {
            self.sessions.invalidate_api_key(kid, uid).await;
        }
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
        self.issue_session_for_user_with_options(
            user_id,
            provider,
            None,
            ip,
            ua,
            lifetime_days,
            None,
        )
        .await
    }

    /// Issues a session with explicit provider provenance (`auth_provider` + optional
    /// `auth_subject` for Forward-Auth live re-validation) and optionally revokes an existing
    /// session token to prevent session fixation on re-login.
    #[allow(clippy::too_many_arguments)]
    pub async fn issue_session_for_user_with_options(
        &self,
        user_id: UserId,
        provider: &str,
        auth_subject: Option<String>,
        ip: Option<String>,
        ua: Option<String>,
        lifetime_days: Option<i64>,
        previous_session_token: Option<&str>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let prev_hash = previous_session_token
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(sha256_hex);
        let session_id = SessionId::new_v4();
        let now = Utc::now();
        let days = lifetime_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = now + chrono::Duration::days(days);
        let provider_owned: String = provider.chars().take(32).collect();
        let subject_owned = auth_subject.map(|s| s.chars().take(255).collect::<String>());
        let uid_str = user_id.to_string();
        let before_epoch = self.sessions.epoch();

        let (result, deleted_prev) = self
            .db
            .write_tx(|tx| {
                let token_hash = token_hash.clone();
                let prev_hash = prev_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                let provider = provider_owned.clone();
                let subject = subject_owned.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user.disabled {
                        return Ok::<(Option<AuthPrincipal>, bool), CoreError>((None, false));
                    }

                    let mut deleted_prev = false;
                    if let Some(ref ph) = prev_hash {
                        let res = sessions::Entity::delete_many()
                            .filter(sessions::Column::TokenHash.eq(ph))
                            .exec(tx)
                            .await?;
                        deleted_prev = res.rows_affected > 0;
                    }

                    let mut principal = load_principal_conn(tx, &user).await?;
                    principal.session_token_hash = Some(token_hash.clone());
                    principal.session_provider = Some(provider.clone());
                    principal.session_subject = subject.clone();

                    sessions::ActiveModel {
                        id: Set(session_id.to_string()),
                        user_id: Set(user.id.clone()),
                        token_hash: Set(token_hash),
                        ip_address: Set(ip.clone()),
                        user_agent: Set(ua.clone()),
                        auth_provider: Set(Some(provider.clone())),
                        auth_subject: Set(subject),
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
                    Ok((Some(principal), deleted_prev))
                })
            })
            .await?;

        let expected_epoch = if deleted_prev {
            if let Some(ref ph) = prev_hash {
                self.sessions.invalidate(ph).await;
            }
            before_epoch + 1
        } else {
            before_epoch
        };

        let Some(mut principal) = result else {
            self.record_login_failed(Some(&uid_str), provider, ip.as_deref(), ua.as_deref())
                .await;
            return Err(CoreError::Unauthorized("Account is disabled".to_string()));
        };

        principal.credential_expires_at = Some(expires_at);
        principal.auth_epoch = expected_epoch;
        self.sessions
            .insert_if_epoch(
                token_hash,
                CachedSession {
                    principal: principal.clone(),
                    expires_at,
                },
                expected_epoch,
            )
            .await;

        Ok((principal, raw_token))
    }

    /// CLI / out-of-band password recovery for an Admin account.
    /// Verifies the target user holds the `Admin` role, resets their password, re-enables the
    /// account, re-enables `local_auth_enabled` if it had been disabled, revokes all active
    /// sessions and API keys, and writes a security audit event (IAM-08).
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

        let (uid, reenabled_local_auth) = self
            .db
            .write_tx(|tx| {
                let uname = uname.clone();
                let pw_hash = pw_hash.clone();
                Box::pin(async move {
                    let user = find_user_by_username_ci(tx, &uname)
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

                    let canonical_username = user.username.clone();
                    let mut am: users::ActiveModel = user.into();
                    am.password_hash = Set(Some(pw_hash));
                    am.disabled = Set(false);
                    am.updated_at = Set(now);
                    am.update(tx).await?;

                    // Revoke all persisted sessions, API keys, and personal calendar feed tokens
                    // for this compromised/locked Admin.
                    sessions::Entity::delete_many()
                        .filter(sessions::Column::UserId.eq(uid.to_string()))
                        .exec(tx)
                        .await?;
                    api_keys::Entity::delete_many()
                        .filter(api_keys::Column::UserId.eq(uid.to_string()))
                        .exec(tx)
                        .await?;
                    marquee_db::entities::user_calendar_tokens::Entity::delete_by_id(
                        uid.to_string(),
                    )
                    .exec(tx)
                    .await?;

                    // Re-enable local password login if an admin had disabled it and locked themselves out.
                    let mut reenabled_local_auth = false;
                    if let Some(auth_row) = settings::Entity::find_by_id(CONFIG_KEY_AUTH)
                        .one(tx)
                        .await?
                        && let Ok(mut parsed) =
                            serde_json::from_str::<serde_json::Value>(&auth_row.value_text)
                        && let Some(obj) = parsed.as_object_mut()
                        && obj.get("local_auth_enabled").and_then(|v| v.as_bool()) == Some(false)
                    {
                        obj.insert(
                            "local_auth_enabled".to_string(),
                            serde_json::Value::Bool(true),
                        );
                        let encoded = serde_json::to_string(&parsed)
                            .map_err(|e| CoreError::Internal(e.into()))?;
                        let mut auth_am: settings::ActiveModel = auth_row.into();
                        auth_am.value_text = Set(encoded);
                        auth_am.updated_at = Set(now);
                        auth_am.update(tx).await?;
                        reenabled_local_auth = true;
                    }

                    record_audit_tx(
                        tx,
                        Some(&uid.to_string()),
                        "auth.admin_recovery",
                        Some("cli"),
                        None,
                        None,
                        Some(serde_json::json!({
                            "username": canonical_username,
                            "reenabled_local_auth": reenabled_local_auth,
                        })),
                    )
                    .await?;
                    Ok::<(UserId, bool), CoreError>((uid, reenabled_local_auth))
                })
            })
            .await?;

        if reenabled_local_auth && let Some(ref config_store) = self.config_store {
            config_store.invalidate_key(CONFIG_KEY_AUTH).await;
        }
        self.sessions.invalidate_user(uid).await;
        Ok(uid)
    }
}
