//! Local username/password login, initial setup, and logout flows.
//!
//! Owns `find_user_by_username_ci`, `non_empty_password_hash`, `is_initialized`,
//! `initial_setup*`, `login_local*`, and `logout*`.
//! Does *not* own password changes/recovery (`auth::passwords`) or session verification
//! (`auth::sessions`).
//! Invariants: Argon2id runs outside DB write TXs; `login_local_with_options` re-checks
//! `local_auth_enabled` inside `write_tx`; non-ASCII table-scan fallback is gated to SQLite;
//! `user_agent` is capped at 512 chars.

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, PaginatorTrait,
    QueryFilter, Set,
    sea_query::{Expr, ExprTrait, Func},
};

use marquee_db::PgLockExt;
use marquee_db::entities::{roles, sessions, user_roles, users};
use marquee_domain::{SessionId, UserId, permissions::ROLE_ADMIN};

use crate::crypto::{generate_opaque_token, sha256_hex};
use crate::error::{CoreError, is_unique_violation};

use super::audit::truncate_user_agent;
use super::{
    AuditContext, AuthPrincipal, AuthService, CachedSession, load_auth_login_policy_tx,
    load_principal_conn, normalize_and_validate_email, record_audit_tx, validate_username,
};

// Valid 32-byte Argon2id dummy hash used to equalize work when a username does not exist.
const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRmb3J0aW1pbmc$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

pub(super) const SESSION_LIFETIME_DAYS: i64 = 30;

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
    if trimmed.is_ascii() || conn.get_database_backend() != DatabaseBackend::Sqlite {
        return Ok(None);
    }
    let all = users::Entity::find().all(conn).await?;
    Ok(all
        .into_iter()
        .find(|u| u.username.to_lowercase() == lower_unicode))
}

pub(super) fn non_empty_password_hash(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|h| !h.is_empty())
}

impl AuthService {
    pub(super) async fn record_login_failed(
        &self,
        user_id: Option<&str>,
        provider: &str,
        ip: Option<&str>,
        ua: Option<&str>,
    ) {
        let user_id = user_id.map(str::to_string);
        let provider = provider.to_string();
        let ip = ip.map(str::to_string);
        let ua = ua.map(truncate_user_agent);
        let _ = self
            .db
            .write_tx_retry(|tx| {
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
        if self.is_initialized().await? {
            return Err(CoreError::Conflict(
                "Initial setup has already been completed".to_string(),
            ));
        }

        let username = validate_username(&req.username, "username")?;
        let email = normalize_and_validate_email(req.email.as_deref(), "email")?;
        let pw_hash = self.hash_secret_password_for_user(&req.password).await?;

        let raw_token = generate_opaque_token();
        let token_hash = sha256_hex(&raw_token);
        let session_id = SessionId::new_v4();
        let user_id = UserId::new_v7();
        let now = Utc::now();
        let now_fixed = now.fixed_offset();
        let lifetime_days = ttl_days.unwrap_or(SESSION_LIFETIME_DAYS).clamp(1, 365);
        let expires_at = (now + chrono::Duration::days(lifetime_days)).fixed_offset();
        let ua = ua.map(|s| truncate_user_agent(&s));
        let before_epoch = self.sessions.epoch();

        let principal = self
            .db
            .write_tx_retry(|tx| {
                let username = username.clone();
                let email = email.clone();
                let pw_hash = pw_hash.clone();
                let token_hash = token_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    let admin_role = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN))
                        .filter(roles::Column::IsSystem.eq(true))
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
                        client_kind: Set("web".to_string()),
                        ..Default::default()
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
                    session_id: Some(session_id),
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
        let ua = ua.map(|s| truncate_user_agent(&s));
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

        if !self.verify_password_offloaded(password, pw_hash).await? || user.disabled {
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

        let env_proxy = self.env_trusted_proxies_configured();
        let tx_res = self
            .db
            .write_tx_retry(|tx| {
                let user_id = user.id.clone();
                let expected_hash = user.password_hash.clone();
                let token_hash = token_hash.clone();
                let prev_hash = prev_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                Box::pin(async move {
                    let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                    if !policy.local_auth_enabled {
                        return Err(CoreError::Forbidden(
                            "Local authentication is disabled".to_string(),
                        ));
                    }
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
                        client_kind: Set("web".to_string()),
                        ..Default::default()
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
            .await;

        let (mut principal, deleted_prev) = match tx_res {
            Ok(ok) => ok,
            Err(err) => {
                if matches!(err, CoreError::Unauthorized(_) | CoreError::Forbidden(_)) {
                    self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua.as_deref())
                        .await;
                }
                return Err(err);
            }
        };

        let entry = CachedSession {
            session_id: Some(session_id),
            principal: principal.clone(),
            expires_at: expires_at.with_timezone(&Utc),
        };
        if deleted_prev && let Some(ref ph) = prev_hash {
            let new_epoch = self
                .sessions
                .invalidate_and_insert(std::slice::from_ref(ph), token_hash, entry, before_epoch)
                .await;
            principal.auth_epoch = new_epoch;
        } else {
            principal.auth_epoch = before_epoch;
            self.sessions
                .insert_if_epoch(
                    token_hash,
                    CachedSession {
                        session_id: Some(session_id),
                        principal: principal.clone(),
                        expires_at: expires_at.with_timezone(&Utc),
                    },
                    before_epoch,
                )
                .await;
        }

        Ok((principal, raw_token))
    }

    /// Authenticates a local username/password and issues a mobile device session token pair
    /// atomically inside a single `write_tx_retry` (policy check + user lock + password re-check).
    pub async fn login_local_device(
        &self,
        username: &str,
        password: &str,
        meta: super::DeviceSessionMeta,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, super::DeviceSessionTokens), CoreError> {
        let valid = meta.validated()?;
        let ua_capped = ua.map(|s| truncate_user_agent(&s));
        let found = find_user_by_username_ci(self.db.read().conn(), username).await?;

        let Some(user) = found else {
            let _ = self
                .verify_password_offloaded(password, DUMMY_PASSWORD_HASH)
                .await;
            self.record_login_failed(None, "local", ip.as_deref(), ua_capped.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        let Some(pw_hash) = non_empty_password_hash(user.password_hash.as_deref()) else {
            let _ = self
                .verify_password_offloaded(password, DUMMY_PASSWORD_HASH)
                .await;
            self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua_capped.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        if !self.verify_password_offloaded(password, pw_hash).await? || user.disabled {
            self.record_login_failed(Some(&user.id), "local", ip.as_deref(), ua_capped.as_deref())
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        }

        let issued = super::device_sessions::GeneratedDeviceSession::new();
        let before_epoch = self.sessions.epoch();
        let env_proxy = self.env_trusted_proxies_configured();
        let tx_res = self
            .db
            .write_tx_retry(|tx| {
                let user_id = user.id.clone();
                let expected_hash = user.password_hash.clone();
                let access_hash = issued.access_hash.clone();
                let refresh_hash = issued.refresh_hash.clone();
                let session_id = issued.session_id;
                let access_expires_at = issued.access_expires_at;
                let refresh_expires_at = issued.refresh_expires_at;
                let now = issued.now;
                let client_kind = valid.client_kind.clone();
                let device_name = valid.device_name.clone();
                let device_model = valid.device_model.clone();
                let app_version = valid.app_version.clone();
                let ip = ip.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    let policy = load_auth_login_policy_tx(tx, env_proxy).await?;
                    if !policy.local_auth_enabled {
                        return Err(CoreError::Forbidden(
                            "Local authentication is disabled".to_string(),
                        ));
                    }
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
                    let tmp_gen = super::device_sessions::GeneratedDeviceSession {
                        session_id,
                        access_token: String::new(),
                        refresh_token: String::new(),
                        access_hash,
                        refresh_hash,
                        access_expires_at,
                        refresh_expires_at,
                        now,
                    };
                    super::device_sessions::insert_device_session_tx(
                        tx,
                        &fresh_user,
                        &tmp_gen,
                        "local",
                        None,
                        "auth.device_login",
                        &client_kind,
                        Some(device_name),
                        device_model,
                        app_version,
                        ip.as_deref(),
                        ua.as_deref(),
                    )
                    .await
                })
            })
            .await;

        let principal = match tx_res {
            Ok(p) => p,
            Err(err) => {
                if matches!(err, CoreError::Unauthorized(_) | CoreError::Forbidden(_)) {
                    self.record_login_failed(
                        Some(&user.id),
                        "local",
                        ip.as_deref(),
                        ua_capped.as_deref(),
                    )
                    .await;
                }
                return Err(err);
            }
        };

        Ok(self.cache_device_session(principal, issued, before_epoch).await)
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
        let exists = sessions::Entity::find()
            .filter(sessions::Column::TokenHash.eq(&token_hash))
            .one(self.db.read().conn())
            .await?
            .is_some();
        if !exists {
            return Ok(());
        }

        let hash_clone = token_hash.clone();
        let ua_capped = audit.user_agent.map(|s| truncate_user_agent(&s));
        let deleted = self
            .db
            .write_tx_retry(|tx| {
                let h = hash_clone.clone();
                let ip = audit.ip_address.clone();
                let ua = ua_capped.clone();
                Box::pin(async move {
                    // Canonical PG lock order: lock `users(uid)` FOR UPDATE before deleting
                    // `sessions` and inserting `audit_logs` (prevents 40P01 with user mutations).
                    let Some(peek) = sessions::Entity::find()
                        .filter(sessions::Column::TokenHash.eq(&h))
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    let uid = peek.user_id.clone();
                    let _ = users::Entity::find_by_id(&uid)
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?;
                    if let Some(sess) = sessions::Entity::find()
                        .filter(sessions::Column::TokenHash.eq(&h))
                        .one(tx)
                        .await?
                    {
                        sessions::Entity::delete_by_id(&sess.id).exec(tx).await?;
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.logout",
                            sess.auth_provider.as_deref(),
                            ip.as_deref(),
                            ua.as_deref(),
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::verify_password;

    #[test]
    fn dummy_password_hash_parses_and_rejects_wrong_password() {
        assert!(argon2::PasswordHash::new(DUMMY_PASSWORD_HASH).is_ok());
        assert!(!verify_password("wrong", DUMMY_PASSWORD_HASH));
    }
}
