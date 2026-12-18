mod api_keys;
mod audit;
mod sessions;

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseBackend, DatabaseTransaction, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;
use zeroize::Zeroizing;

use marquee_db::{
    DbPools,
    entities::{role_permissions, roles, user_permission_overrides, user_roles, users},
};
use marquee_domain::permissions::{
    PermissionOverride, RolePolicy, compute_effective_permissions,
};
pub use marquee_domain::permissions::{
    ALL_PERMISSIONS, ROLE_ADMIN, ROLE_MODERATOR, ROLE_REQUESTER, ROLE_USER, ROLE_VIEWER,
};
use marquee_domain::{ApiKeyId, PermissionEffect, UserId};

use crate::crypto::{MAX_PASSWORD_BYTES, hash_password, verify_password};
use crate::error::CoreError;

pub(crate) use self::audit::record_audit_tx;

pub(crate) const MAX_USERNAME_LEN: usize = 64;
pub(crate) const MAX_EMAIL_LEN: usize = 254;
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

    /// Returns `true` only when the principal holds the system `Admin` role and is not
    /// constrained by a scoped API key.
    pub fn is_effective_admin(&self) -> bool {
        !matches!(self.auth_method, AuthMethod::ApiKey { scoped: true })
            && self.roles.iter().any(|r| r == ROLE_ADMIN)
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
    pub expires_at: Option<DateTime<Utc>>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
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
        self.cache.run_pending_tasks().await;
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
        let pw = Zeroizing::new(password.to_string());
        tokio::task::spawn_blocking(move || hash_password(&pw))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Argon2 worker join failed: {e}")))?
            .map_err(|e| CoreError::validation(e.to_string(), Some("password")))
    }

    async fn verify_password_offloaded(
        &self,
        password: &str,
        pw_hash: &str,
    ) -> Result<bool, CoreError> {
        if password.len() > MAX_PASSWORD_BYTES {
            return Ok(false);
        }
        let _permit = self
            .password_semaphore
            .acquire()
            .await
            .map_err(|_| CoreError::Internal(anyhow::anyhow!("Password semaphore closed")))?;
        let pw = Zeroizing::new(password.to_string());
        let hash = pw_hash.to_string();
        tokio::task::spawn_blocking(move || verify_password(&pw, &hash))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Argon2 worker join failed: {e}")))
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
}

pub(crate) fn validate_username(raw: &str, field: &'static str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Username must not contain control characters",
            Some(field),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_USERNAME_LEN {
        return Err(CoreError::validation(
            format!("Username must be between 1 and {MAX_USERNAME_LEN} characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn normalize_and_validate_email(
    raw: Option<&str>,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(raw_str) = raw else {
        return Ok(None);
    };
    if raw_str.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Email must not contain control characters",
            Some(field),
        ));
    }
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_EMAIL_LEN {
        return Err(CoreError::validation(
            format!("Email must be at most {MAX_EMAIL_LEN} characters"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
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
    let user_id: UserId = user.id.parse().map_err(|e| {
        CoreError::Internal(anyhow::anyhow!("invalid user UUID '{}': {e}", user.id))
    })?;

    let links = user_roles::Entity::find()
        .filter(user_roles::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;

    let mut role_ids: Vec<i64> = links.into_iter().map(|l| l.role_id).collect();
    role_ids.sort_unstable();
    role_ids.dedup();

    let assigned_roles = if role_ids.is_empty() {
        Vec::new()
    } else {
        roles::Entity::find()
            .filter(roles::Column::Id.is_in(role_ids.clone()))
            .order_by_asc(roles::Column::Name)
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
        .order_by_asc(user_permission_overrides::Column::Permission)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_username_enforces_length_and_control_chars() {
        assert_eq!(validate_username("  alice  ", "username").unwrap(), "alice");
        assert!(validate_username("   ", "username").is_err());
        assert!(validate_username(&"a".repeat(65), "username").is_err());
        assert!(validate_username("alice\nadmin", "username").is_err());
        assert!(validate_username("alice\0", "username").is_err());
    }

    #[test]
    fn normalize_and_validate_email_handles_blanks_controls_and_length() {
        assert_eq!(
            normalize_and_validate_email(Some("   "), "email").unwrap(),
            None
        );
        assert_eq!(
            normalize_and_validate_email(Some(" a@b.com "), "email").unwrap(),
            Some("a@b.com".to_string())
        );
        assert!(normalize_and_validate_email(Some("a@b.com\n"), "email").is_err());
        let too_long = format!("{}@example.com", "a".repeat(250));
        assert!(normalize_and_validate_email(Some(&too_long), "email").is_err());
    }

    #[tokio::test]
    async fn session_store_invalidate_all_bumps_epoch_and_evicts_immediately() {
        let store = SessionStore::new();
        let uid = UserId::new_v7();
        let principal = AuthPrincipal {
            user_id: uid,
            username: "alice".to_string(),
            email: None,
            roles: vec!["Admin".to_string()],
            permissions: BTreeSet::new(),
            auth_method: AuthMethod::Session,
        };
        store
            .cache
            .insert(
                "hash-1".to_string(),
                CachedSession {
                    principal,
                    expires_at: Utc::now() + chrono::Duration::hours(1),
                },
            )
            .await;
        assert!(store.cache.get("hash-1").await.is_some());
        let before = store.epoch();
        store.invalidate_all().await;
        assert!(store.epoch() > before);
        assert!(store.cache.get("hash-1").await.is_none());
    }
}
