use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;

use marquee_db::{
    DbPools,
    entities::{
        api_keys, audit_logs, role_permissions, roles, sessions, user_permission_overrides,
        user_roles, users,
    },
};
use marquee_domain::permissions::{
    PermissionOverride, RolePolicy, compute_effective_permissions,
};
pub use marquee_domain::permissions::{
    ALL_PERMISSIONS, ROLE_ADMIN, ROLE_MODERATOR, ROLE_USER, ROLE_VIEWER,
};
use marquee_domain::{ApiKeyId, PermissionEffect, SessionId, UserId};

use crate::crypto::{
    MAX_PASSWORD_BYTES, generate_opaque_token, hash_password, sha256_hex, verify_password,
};
use crate::error::{CoreError, is_unique_violation};

// Valid 32-byte Argon2id dummy hash used to equalize work when a username does not exist.
const DUMMY_PASSWORD_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRmb3J0aW1pbmc$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

const SESSION_LIFETIME_DAYS: i64 = 30;
const API_KEY_PREFIX: &str = "mqk_";
const MAX_API_KEYS_PER_USER: u64 = 50;
const MAX_PASSWORD_CONCURRENCY: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Session,
    ApiKey { scoped: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPrincipal {
    pub user_id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub permissions: BTreeSet<String>,
    pub auth_method: AuthMethod,
}

impl AuthPrincipal {
    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.contains(perm)
    }

    pub fn require_permission(&self, perm: &str) -> Result<(), CoreError> {
        if self.has_permission(perm) {
            Ok(())
        } else {
            Err(CoreError::Forbidden(format!(
                "Missing required permission '{perm}'"
            )))
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetupRequest {
    pub username: String,
    pub email: Option<String>,
    pub password: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiKeySummary {
    pub id: ApiKeyId,
    pub name: String,
    pub key_prefix: String,
    pub scopes: Option<Vec<String>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone)]
struct CachedSession {
    principal: AuthPrincipal,
    expires_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct SessionStore {
    cache: Cache<String, CachedSession>,
    invalidation_epoch: Arc<AtomicU64>,
}

impl SessionStore {
    pub fn new() -> Self {
        Self {
            cache: Cache::builder()
                .max_capacity(2048)
                .time_to_live(Duration::from_secs(30))
                .support_invalidation_closures()
                .build(),
            invalidation_epoch: Arc::new(AtomicU64::new(0)),
        }
    }

    fn epoch(&self) -> u64 {
        self.invalidation_epoch.load(Ordering::Acquire)
    }

    pub async fn invalidate(&self, token_hash: &str) {
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.invalidate(token_hash).await;
    }

    pub async fn invalidate_user(&self, user_id: UserId) {
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self
            .cache
            .invalidate_entries_if(move |_, v| v.principal.user_id == user_id);
        self.cache.run_pending_tasks().await;
    }

    pub async fn invalidate_all(&self) {
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.invalidate_all();
    }
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub struct AuthService {
    db: DbPools,
    sessions: SessionStore,
    api_key_touch_cache: Cache<i64, ()>,
    password_semaphore: Arc<Semaphore>,
    task_tracker: Option<TaskTracker>,
}

impl AuthService {
    pub fn new(db: DbPools) -> Self {
        Self {
            db,
            sessions: SessionStore::new(),
            api_key_touch_cache: Cache::builder()
                .max_capacity(4096)
                .time_to_live(Duration::from_secs(300))
                .build(),
            password_semaphore: Arc::new(Semaphore::new(MAX_PASSWORD_CONCURRENCY)),
            task_tracker: None,
        }
    }

    pub fn with_task_tracker(mut self, tracker: TaskTracker) -> Self {
        self.task_tracker = Some(tracker);
        self
    }

    pub fn sessions(&self) -> &SessionStore {
        &self.sessions
    }

    async fn hash_password_offloaded(&self, password: &str) -> Result<String, CoreError> {
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(CoreError::validation(
                format!("Password must not exceed {MAX_PASSWORD_BYTES} bytes"),
                Some("password"),
            ));
        }
        let _permit = self
            .password_semaphore
            .acquire()
            .await
            .map_err(|_| CoreError::Internal(anyhow::anyhow!("Password semaphore closed")))?;
        let pw = password.to_string();
        tokio::task::spawn_blocking(move || hash_password(&pw))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Argon2 worker join failed: {e}")))?
            .map_err(|e| CoreError::validation(e.to_string(), Some("password")))
    }

    async fn verify_password_offloaded(&self, password: &str, pw_hash: &str) -> Result<bool, CoreError> {
        if password.len() > MAX_PASSWORD_BYTES {
            return Ok(false);
        }
        let _permit = self
            .password_semaphore
            .acquire()
            .await
            .map_err(|_| CoreError::Internal(anyhow::anyhow!("Password semaphore closed")))?;
        let pw = password.to_string();
        let hash = pw_hash.to_string();
        tokio::task::spawn_blocking(move || verify_password(&pw, &hash))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Argon2 worker join failed: {e}")))
    }

    pub async fn is_initialized(&self) -> Result<bool, CoreError> {
        let count = users::Entity::find().count(self.db.read().conn()).await?;
        Ok(count > 0)
    }

    pub async fn initial_setup(
        &self,
        req: SetupRequest,
        ip: Option<String>,
        ua: Option<String>,
    ) -> Result<(AuthPrincipal, String), CoreError> {
        let username = req.username.trim().to_string();
        if username.is_empty() || username.len() > 64 {
            return Err(CoreError::validation(
                "Username must be between 1 and 64 characters",
                Some("username"),
            ));
        }
        if req.password.len() < 8 {
            return Err(CoreError::validation(
                "Password must be at least 8 characters",
                Some("password"),
            ));
        }
        let email = req
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref e) = email
            && e.len() > 255
        {
            return Err(CoreError::validation(
                "Email must not exceed 255 characters",
                Some("email"),
            ));
        }

        let pw_hash = self.hash_password_offloaded(&req.password).await?;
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
                    let mut admin_query = roles::Entity::find()
                        .filter(roles::Column::Name.eq(ROLE_ADMIN));
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        admin_query = admin_query.lock_exclusive();
                    }
                    let admin_role = admin_query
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
            let _ = self.verify_password_offloaded(password, DUMMY_PASSWORD_HASH).await;
            let _ = self
                .db
                .write_tx(|tx| {
                    let ip = ip.clone();
                    let ua = ua.clone();
                    Box::pin(async move {
                        record_audit_tx(
                            tx,
                            None,
                            "auth.login_failed",
                            Some("local"),
                            ip.as_deref(),
                            ua.as_deref(),
                            None,
                        )
                        .await
                    })
                })
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        let Some(ref pw_hash) = user.password_hash else {
            let _ = self.verify_password_offloaded(password, DUMMY_PASSWORD_HASH).await;
            let uid = user.id.clone();
            let _ = self
                .db
                .write_tx(|tx| {
                    let uid = uid.clone();
                    let ip = ip.clone();
                    let ua = ua.clone();
                    Box::pin(async move {
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.login_failed",
                            Some("local"),
                            ip.as_deref(),
                            ua.as_deref(),
                            None,
                        )
                        .await
                    })
                })
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        };

        if !self.verify_password_offloaded(password, pw_hash).await? {
            let uid = user.id.clone();
            let _ = self
                .db
                .write_tx(|tx| {
                    let uid = uid.clone();
                    let ip = ip.clone();
                    let ua = ua.clone();
                    Box::pin(async move {
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.login_failed",
                            Some("local"),
                            ip.as_deref(),
                            ua.as_deref(),
                            None,
                        )
                        .await
                    })
                })
                .await;
            return Err(CoreError::Unauthorized(
                "Invalid username or password".to_string(),
            ));
        }

        if user.disabled {
            let uid = user.id.clone();
            let _ = self
                .db
                .write_tx(|tx| {
                    let uid = uid.clone();
                    let ip = ip.clone();
                    let ua = ua.clone();
                    Box::pin(async move {
                        record_audit_tx(
                            tx,
                            Some(&uid),
                            "auth.login_failed",
                            Some("local"),
                            ip.as_deref(),
                            ua.as_deref(),
                            None,
                        )
                        .await
                    })
                })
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
        let token_hash = sha256_hex(raw_token);
        let hash_clone = token_hash.clone();
        self.db
            .write_tx(|tx| {
                let h = hash_clone.clone();
                Box::pin(async move {
                    sessions::Entity::delete_many()
                        .filter(sessions::Column::TokenHash.eq(h))
                        .exec(tx)
                        .await?;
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
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<(), CoreError> {
        let uid_str = user_id.to_string();
        let existing = users::Entity::find_by_id(&uid_str)
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;

        if let Some(ref existing_hash) = existing.password_hash {
            let cur = current_password.unwrap_or("");
            if cur.is_empty() || !self.verify_password_offloaded(cur, existing_hash).await? {
                return Err(CoreError::Unauthorized(
                    "Current password is incorrect".to_string(),
                ));
            }
        }

        let verified_hash = existing.password_hash.clone();
        let new_hash = self.hash_password_for_user(new_password).await?;
        let keep_hash = keep_session_token.map(sha256_hex);
        let now = Utc::now().fixed_offset();
        let ip_owned = ip.map(str::to_string);
        let ua_owned = user_agent.map(str::to_string);

        let revoked_hashes = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let verified_hash = verified_hash.clone();
                let new_hash = new_hash.clone();
                let keep_hash = keep_hash.clone();
                let ip = ip_owned.clone();
                let ua = ua_owned.clone();
                Box::pin(async move {
                    let row = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound("User not found".to_string()))?;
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
                        ip.as_deref(),
                        ua.as_deref(),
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
            return Err(CoreError::Unauthorized("Invalid or expired session".to_string()));
        };

        let expires_at = sess.expires_at.with_timezone(&Utc);
        if expires_at <= now {
            return Err(CoreError::Unauthorized("Session expired".to_string()));
        }

        let Some(user) = users::Entity::find_by_id(&sess.user_id)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized("Session user not found".to_string()));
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

    pub async fn create_api_key(
        &self,
        user_id: UserId,
        name: &str,
        scopes: Option<Vec<String>>,
    ) -> Result<(ApiKeySummary, String), CoreError> {
        self.create_api_key_with_audit(user_id, name, scopes, None, None)
            .await
    }

    pub async fn create_api_key_with_audit(
        &self,
        user_id: UserId,
        name: &str,
        scopes: Option<Vec<String>>,
        ip: Option<&str>,
        ua: Option<&str>,
    ) -> Result<(ApiKeySummary, String), CoreError> {
        let clean_name = name.trim();
        if clean_name.is_empty() || clean_name.len() > 128 {
            return Err(CoreError::validation(
                "API key name must be between 1 and 128 characters",
                Some("name"),
            ));
        }

        let clean_scopes = match scopes {
            Some(list) => {
                let mut deduped = BTreeSet::new();
                for item in list {
                    let trimmed = item.trim();
                    if !trimmed.is_empty() {
                        if !ALL_PERMISSIONS.contains(&trimmed) {
                            return Err(CoreError::validation(
                                format!("Unknown permission scope '{trimmed}'"),
                                Some("scopes"),
                            ));
                        }
                        deduped.insert(trimmed.to_string());
                    }
                }
                if deduped.is_empty() {
                    return Err(CoreError::validation(
                        "Scoped API keys must include at least one valid permission; omit scopes for an unrestricted key",
                        Some("scopes"),
                    ));
                }
                Some(deduped.into_iter().collect::<Vec<_>>())
            }
            None => None,
        };

        let raw_key = format!("{API_KEY_PREFIX}{}", generate_opaque_token());
        let key_prefix: String = raw_key.chars().take(12).collect();
        let key_hash = sha256_hex(&raw_key);
        let scopes_json = clean_scopes
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| CoreError::Internal(e.into()))?;
        let now = Utc::now().fixed_offset();
        let ip_owned = ip.map(str::to_string);
        let ua_owned = ua.map(str::to_string);

        let inserted = self
            .db
            .write_tx(|tx| {
                let uid = user_id.to_string();
                let name = clean_name.to_string();
                let prefix = key_prefix.clone();
                let hash = key_hash.clone();
                let scopes_json = scopes_json.clone();
                let ip = ip_owned.clone();
                let ua = ua_owned.clone();
                Box::pin(async move {
                    let mut user_query = users::Entity::find_by_id(&uid);
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        user_query = user_query.lock_exclusive();
                    }
                    if user_query.one(tx).await?.is_none() {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    }

                    let existing_count = api_keys::Entity::find()
                        .filter(api_keys::Column::UserId.eq(&uid))
                        .count(tx)
                        .await?;
                    if existing_count >= MAX_API_KEYS_PER_USER {
                        return Err(CoreError::validation(
                            format!("Cannot exceed {MAX_API_KEYS_PER_USER} API keys per user"),
                            Some("name"),
                        ));
                    }

                    let row = api_keys::ActiveModel {
                        user_id: Set(uid.clone()),
                        name: Set(name),
                        key_prefix: Set(prefix),
                        key_hash: Set(hash),
                        scopes_json: Set(scopes_json),
                        last_used_at: Set(None),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    record_audit_tx(
                        tx,
                        Some(&uid),
                        "api_key.created",
                        None,
                        ip.as_deref(),
                        ua.as_deref(),
                        Some(serde_json::json!({ "api_key_id": row.id, "name": row.name })),
                    )
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await?;

        Ok((
            ApiKeySummary {
                id: ApiKeyId::new(inserted.id),
                name: inserted.name,
                key_prefix: inserted.key_prefix,
                scopes: clean_scopes,
                last_used_at: None,
                created_at: inserted.created_at.with_timezone(&Utc),
            },
            raw_key,
        ))
    }

    pub async fn list_api_keys(&self, user_id: UserId) -> Result<Vec<ApiKeySummary>, CoreError> {
        let rows = api_keys::Entity::find()
            .filter(api_keys::Column::UserId.eq(user_id.to_string()))
            .order_by_desc(api_keys::Column::CreatedAt)
            .all(self.db.read().conn())
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| ApiKeySummary {
                id: ApiKeyId::new(r.id),
                name: r.name,
                key_prefix: r.key_prefix,
                scopes: r
                    .scopes_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok()),
                last_used_at: r.last_used_at.map(|dt| dt.with_timezone(&Utc)),
                created_at: r.created_at.with_timezone(&Utc),
            })
            .collect())
    }

    pub async fn delete_api_key(&self, user_id: UserId, id: ApiKeyId) -> Result<(), CoreError> {
        self.delete_api_key_with_audit(user_id, id, None, None).await
    }

    pub async fn delete_api_key_with_audit(
        &self,
        user_id: UserId,
        id: ApiKeyId,
        ip: Option<&str>,
        ua: Option<&str>,
    ) -> Result<(), CoreError> {
        let ip_owned = ip.map(str::to_string);
        let ua_owned = ua.map(str::to_string);
        self.db
            .write_tx(|tx| {
                let uid = user_id.to_string();
                let ip = ip_owned.clone();
                let ua = ua_owned.clone();
                Box::pin(async move {
                    let res = api_keys::Entity::delete_many()
                        .filter(api_keys::Column::Id.eq(id.as_i64()))
                        .filter(api_keys::Column::UserId.eq(&uid))
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound("API key not found".to_string()));
                    }
                    record_audit_tx(
                        tx,
                        Some(&uid),
                        "api_key.deleted",
                        None,
                        ip.as_deref(),
                        ua.as_deref(),
                        Some(serde_json::json!({ "api_key_id": id.as_i64() })),
                    )
                    .await?;
                    Ok(())
                })
            })
            .await
    }

    pub async fn authenticate_api_key(&self, raw_key: &str) -> Result<AuthPrincipal, CoreError> {
        let hash = sha256_hex(raw_key.trim());
        let Some(key_row) = api_keys::Entity::find()
            .filter(api_keys::Column::KeyHash.eq(&hash))
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized("Invalid API key".to_string()));
        };

        let Some(user) = users::Entity::find_by_id(&key_row.user_id)
            .one(self.db.read().conn())
            .await?
        else {
            return Err(CoreError::Unauthorized("API key owner not found".to_string()));
        };
        if user.disabled {
            return Err(CoreError::Forbidden("Account is disabled".to_string()));
        }

        let mut principal = load_principal_conn(self.db.read().conn(), &user).await?;
        if let Some(scopes_raw) = key_row.scopes_json.as_deref() {
            let Ok(scopes) = serde_json::from_str::<Vec<String>>(scopes_raw) else {
                return Err(CoreError::Unauthorized(
                    "API key has invalid scopes".to_string(),
                ));
            };
            if scopes.is_empty() {
                return Err(CoreError::Unauthorized(
                    "API key has empty scopes".to_string(),
                ));
            }
            let allowed: BTreeSet<String> = scopes.into_iter().collect();
            principal.permissions.retain(|p| allowed.contains(p));
            principal.auth_method = AuthMethod::ApiKey { scoped: true };
        } else {
            principal.auth_method = AuthMethod::ApiKey { scoped: false };
        }

        let touch_entry = self.api_key_touch_cache.entry(key_row.id).or_insert(()).await;
        if touch_entry.is_fresh() {
            let key_id = key_row.id;
            let db = self.db.clone();
            let fut = async move {
                let now = Utc::now().fixed_offset();
                let _ = db
                    .write_tx(|tx| {
                        Box::pin(async move {
                            api_keys::Entity::update_many()
                                .col_expr(
                                    api_keys::Column::LastUsedAt,
                                    sea_orm::sea_query::Expr::value(Some(now)),
                                )
                                .filter(api_keys::Column::Id.eq(key_id))
                                .exec(tx)
                                .await?;
                            Ok::<(), sea_orm::DbErr>(())
                        })
                    })
                    .await;
            };
            if let Some(tracker) = &self.task_tracker {
                tracker.spawn(fut);
            } else {
                tokio::spawn(fut);
            }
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

    pub async fn record_audit(
        &self,
        user_id: Option<UserId>,
        event_type: &str,
        provider: Option<&str>,
        ctx: AuditContext,
        details: Option<serde_json::Value>,
    ) -> Result<(), CoreError> {
        let user_id_str = user_id.map(|u| u.to_string());
        let event_type = event_type.to_string();
        let provider = provider.map(str::to_string);
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        user_id_str.as_deref(),
                        &event_type,
                        provider.as_deref(),
                        ctx.ip_address.as_deref(),
                        ctx.user_agent.as_deref(),
                        details,
                    )
                    .await
                })
            })
            .await
    }

    pub async fn prune_audit_logs(&self, older_than_days: i64) -> Result<u64, CoreError> {
        let cutoff = (Utc::now() - chrono::Duration::days(older_than_days)).fixed_offset();
        let affected = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = audit_logs::Entity::delete_many()
                        .filter(audit_logs::Column::CreatedAt.lt(cutoff))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        Ok(affected)
    }

    pub async fn hash_password_for_user(&self, password: &str) -> Result<String, CoreError> {
        if password.len() < 8 {
            return Err(CoreError::validation(
                "Password must be at least 8 characters",
                Some("password"),
            ));
        }
        self.hash_password_offloaded(password).await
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

        let principal = self
            .db
            .write_tx(|tx| {
                let token_hash = token_hash.clone();
                let ip = ip.clone();
                let ua = ua.clone();
                let provider = provider_owned.clone();
                let uid_str = uid_str.clone();
                Box::pin(async move {
                    let user = users::Entity::find_by_id(&uid_str)
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("User {user_id} not found")))?;
                    if user.disabled {
                        return Err(CoreError::Unauthorized("Account is disabled".to_string()));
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
                    Ok::<AuthPrincipal, CoreError>(principal)
                })
            })
            .await?;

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

pub async fn ensure_not_last_admin(
    tx: &DatabaseTransaction,
    target_user_id: UserId,
) -> Result<(), CoreError> {
    let mut admin_query = roles::Entity::find().filter(roles::Column::Name.eq(ROLE_ADMIN));
    if tx.get_database_backend() == DatabaseBackend::Postgres {
        admin_query = admin_query.lock_exclusive();
    }
    let Some(admin_role) = admin_query.one(tx).await? else {
        return Ok(());
    };

    let mut user_query = users::Entity::find_by_id(target_user_id.to_string());
    if tx.get_database_backend() == DatabaseBackend::Postgres {
        user_query = user_query.lock_exclusive();
    }
    let Some(target_user) = user_query.one(tx).await? else {
        return Ok(());
    };
    if target_user.disabled {
        return Ok(());
    }

    let target_has_admin = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&target_user.id))
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .one(tx)
        .await?
        .is_some();
    if !target_has_admin {
        return Ok(());
    }

    let admin_links = user_roles::Entity::find()
        .filter(user_roles::Column::RoleId.eq(admin_role.id))
        .all(tx)
        .await?;
    let mut admin_ids: Vec<String> = admin_links.into_iter().map(|l| l.user_id).collect();
    admin_ids.sort();
    admin_ids.dedup();

    if admin_ids.is_empty() {
        return Ok(());
    }

    let active_admins = users::Entity::find()
        .filter(users::Column::Id.is_in(admin_ids))
        .filter(users::Column::Disabled.eq(false))
        .count(tx)
        .await?;

    if active_admins <= 1 {
        return Err(CoreError::Conflict(
            "Cannot delete, disable, or demote the last active Admin user".to_string(),
        ));
    }
    Ok(())
}

pub(crate) async fn load_principal_conn<C: ConnectionTrait>(
    conn: &C,
    user: &users::Model,
) -> Result<AuthPrincipal, CoreError> {
    let user_id: UserId = user
        .id
        .parse()
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("invalid user UUID '{}': {e}", user.id)))?;

    let links = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;

    let role_ids: Vec<i64> = links.into_iter().map(|l| l.role_id).collect();
    let assigned_roles = if role_ids.is_empty() {
        Vec::new()
    } else {
        roles::Entity::find()
            .filter(roles::Column::Id.is_in(role_ids.clone()))
            .all(conn)
            .await?
    };

    let role_perms = if role_ids.is_empty() {
        Vec::new()
    } else {
        role_permissions::Entity::find()
            .filter(role_permissions::Column::RoleId.is_in(role_ids))
            .all(conn)
            .await?
    };

    let mut perms_by_role: HashMap<i64, Vec<String>> = HashMap::new();
    for rp in role_perms {
        perms_by_role
            .entry(rp.role_id)
            .or_default()
            .push(rp.permission);
    }

    let role_names: Vec<String> = assigned_roles.iter().map(|r| r.name.clone()).collect();
    let role_policies: Vec<RolePolicy> = assigned_roles
        .into_iter()
        .map(|role| {
            let perms = perms_by_role.remove(&role.id).unwrap_or_default();
            RolePolicy {
                name: role.name,
                is_system: role.is_system,
                permissions: perms,
            }
        })
        .collect();

    let override_rows = user_permission_overrides::Entity::find()
        .filter(user_permission_overrides::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;
    let mut overrides = Vec::with_capacity(override_rows.len());
    for ov in override_rows {
        if let Ok(effect) = ov.effect.parse::<PermissionEffect>() {
            overrides.push(PermissionOverride {
                permission: ov.permission,
                effect,
            });
        }
    }

    let permissions = compute_effective_permissions(&role_policies, &overrides);

    Ok(AuthPrincipal {
        user_id,
        username: user.username.clone(),
        email: user.email.clone(),
        roles: role_names,
        permissions,
        auth_method: AuthMethod::Session,
    })
}

/// Request metadata (client IP and User-Agent) attached to security audit entries.
#[derive(Debug, Clone, Default)]
pub struct AuditContext {
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
}

impl AuditContext {
    pub fn new(ip_address: Option<String>, user_agent: Option<String>) -> Self {
        Self {
            ip_address,
            user_agent,
        }
    }
}

pub(crate) async fn record_audit_tx(
    tx: &DatabaseTransaction,
    user_id: Option<&str>,
    event_type: &str,
    provider: Option<&str>,
    ip_address: Option<&str>,
    user_agent: Option<&str>,
    details: Option<serde_json::Value>,
) -> Result<(), CoreError> {
    let details_json = details
        .map(|v| serde_json::to_string(&v))
        .transpose()
        .map_err(|e| CoreError::Internal(e.into()))?;
    audit_logs::ActiveModel {
        user_id: Set(user_id.map(str::to_string)),
        event_type: Set(event_type.to_string()),
        provider: Set(provider.map(str::to_string)),
        ip_address: Set(ip_address.map(str::to_string)),
        user_agent: Set(user_agent.map(str::to_string)),
        details_json: Set(details_json),
        created_at: Set(Utc::now().fixed_offset()),
        ..Default::default()
    }
    .insert(tx)
    .await?;

    if event_type.ends_with("_failed") {
        tracing::warn!(
            event_type,
            user_id = user_id.unwrap_or("-"),
            provider = provider.unwrap_or("-"),
            ip = ip_address.unwrap_or("-"),
            "security audit event"
        );
    } else {
        tracing::info!(
            event_type,
            user_id = user_id.unwrap_or("-"),
            provider = provider.unwrap_or("-"),
            ip = ip_address.unwrap_or("-"),
            "security audit event"
        );
    }
    Ok(())
}
