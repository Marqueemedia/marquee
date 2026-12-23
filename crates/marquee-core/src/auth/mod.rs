//! Core authentication, principal evaluation, session cache/revocation, API keys, and security audit.
//!
//! Owns `AuthPrincipal`, `ActorContext`, `SessionStore` (with real-time `AuthInvalidation`
//! broadcast for SSE termination), `AuthService`, password/email/username validation, and
//! usable last-Admin lockout protection.
//! Does *not* own IAM user/role CRUD (`iam/`), external IdP handshakes (`external_auth/`),
//! or sidecar invite/request policies (`invites/`, `requests/`).
//! Invariants: Argon2id hashing runs on a bounded blocking semaphore outside DB write
//! transactions; session cache insertions verify `SessionStore::epoch()` snapshots taken
//! prior to DB reads/writes; password fields are redacted from `Debug` output.

mod api_keys;
mod audit;
mod calendar_tokens;
mod sessions;

pub use calendar_tokens::CONFIG_KEY_CALENDAR_FEED_TOKEN;

use marquee_db::PgLockExt;
pub(crate) use sessions::find_user_by_username_ci;

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    QueryOrder,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, broadcast};
use tokio_util::task::TaskTracker;
use zeroize::Zeroizing;

use marquee_db::{
    DbPools,
    entities::{
        role_permissions, roles, settings, user_identities, user_permission_overrides, user_roles,
        users,
    },
};
use marquee_domain::permissions::{
    PermissionOverride, RolePolicy, compute_effective_permissions,
};
pub use marquee_domain::permissions::{
    ALL_PERMISSIONS, AuthPolicy, LOGIN_IDENTITY_PROVIDERS, Permission, ROLE_ADMIN, ROLE_MODERATOR,
    ROLE_REQUESTER, ROLE_USER, ROLE_VIEWER, is_login_identity_provider,
};
use marquee_domain::{ApiKeyId, PermissionEffect, UserId};

use crate::config_store::ConfigStore;
use crate::crypto::{MAX_PASSWORD_BYTES, hash_password, verify_password};
use crate::error::CoreError;
use crate::settings::CONFIG_KEY_AUTH;

pub(crate) use self::audit::record_audit_tx;

pub(crate) const MAX_USERNAME_LEN: usize = 64;
const MAX_USERNAME_BYTES: usize = 128;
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
    #[serde(default, skip_serializing)]
    pub api_key_id: Option<ApiKeyId>,
    #[serde(default, skip_serializing)]
    pub session_token_hash: Option<String>,
    #[serde(default, skip_serializing)]
    pub session_provider: Option<String>,
    #[serde(default, skip_serializing)]
    pub session_subject: Option<String>,
    #[serde(default, skip_serializing)]
    pub credential_expires_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing)]
    pub auth_epoch: u64,
}

impl AuthPrincipal {
    pub fn has_permission(&self, perm: &str) -> bool {
        self.permissions.contains(perm)
    }

    pub fn has(&self, perm: Permission) -> bool {
        self.has_permission(perm.as_str())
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

    pub fn require(&self, perm: Permission) -> Result<(), CoreError> {
        self.require_permission(perm.as_str())
    }

    pub fn require_all(&self, perms: &[Permission]) -> Result<(), CoreError> {
        for &perm in perms {
            self.require(perm)?;
        }
        Ok(())
    }

    pub fn require_any(&self, perms: &[Permission]) -> Result<(), CoreError> {
        if perms.iter().any(|&p| self.has(p)) {
            Ok(())
        } else {
            let names: Vec<&str> = perms.iter().map(|p| p.as_str()).collect();
            Err(CoreError::Forbidden(format!(
                "Missing any of required permissions: {}",
                names.join(", ")
            )))
        }
    }

    /// Enforces an interactive browser/cookie session, rejecting API keys.
    pub fn require_session(&self) -> Result<(), CoreError> {
        if matches!(self.auth_method, AuthMethod::Session) {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive session; API keys are not permitted"
                    .to_string(),
            ))
        }
    }

    /// Enforces an interactive session held by an effective system `Admin`.
    pub fn require_admin_session(&self) -> Result<(), CoreError> {
        self.require_session()?;
        if self.is_effective_admin() {
            Ok(())
        } else {
            Err(CoreError::Forbidden(
                "This action requires an interactive Admin session".to_string(),
            ))
        }
    }

    /// Evaluates a declarative [`AuthPolicy`] against this principal.
    pub fn enforce(&self, policy: AuthPolicy) -> Result<(), CoreError> {
        match policy {
            AuthPolicy::Public | AuthPolicy::SelfServiceRead => Ok(()),
            AuthPolicy::SelfServiceSession => self.require_session(),
            AuthPolicy::RequireAll(perms) => self.require_all(perms),
            AuthPolicy::RequireAny(perms) => self.require_any(perms),
            AuthPolicy::SessionAll(perms) => {
                self.require_session()?;
                self.require_all(perms)
            }
            AuthPolicy::SessionAny(perms) => {
                self.require_session()?;
                self.require_any(perms)
            }
            AuthPolicy::SessionAdmin => self.require_admin_session(),
        }
    }
}

/// Authenticated actor + request audit metadata passed into core mutation services.
#[derive(Debug, Clone)]
pub struct ActorContext {
    pub principal: AuthPrincipal,
    pub audit: AuditContext,
}

impl ActorContext {
    pub fn new(principal: AuthPrincipal, audit: AuditContext) -> Self {
        Self { principal, audit }
    }

    pub fn user_id(&self) -> UserId {
        self.principal.user_id
    }

    pub fn require(&self, perm: Permission) -> Result<(), CoreError> {
        self.principal.require(perm)
    }

    pub fn require_session(&self) -> Result<(), CoreError> {
        self.principal.require_session()
    }

    pub fn enforce(&self, policy: AuthPolicy) -> Result<(), CoreError> {
        self.principal.enforce(policy)
    }
}

#[derive(Clone)]
pub struct SetupRequest {
    pub username: String,
    pub email: Option<String>,
    pub password: String,
}

impl fmt::Debug for SetupRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupRequest")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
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

/// Real-time revocation notification emitted by [`SessionStore`] so long-lived streams
/// (such as SSE `/api/v1/events`) can terminate or re-evaluate permissions immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthInvalidation {
    Session { token_hash: String },
    User { user_id: UserId },
    ApiKey { api_key_id: ApiKeyId, user_id: UserId },
    All,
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
    invalidation_lock: Arc<tokio::sync::RwLock<()>>,
    invalidations: broadcast::Sender<AuthInvalidation>,
}

impl SessionStore {
    pub fn new() -> Self {
        let (invalidations, _) = broadcast::channel(256);
        Self {
            cache: Cache::builder()
                .max_capacity(2048)
                .time_to_live(Duration::from_secs(30))
                .support_invalidation_closures()
                .build(),
            invalidation_epoch: Arc::new(AtomicU64::new(0)),
            invalidation_lock: Arc::new(tokio::sync::RwLock::new(())),
            invalidations,
        }
    }

    pub fn subscribe_invalidations(&self) -> broadcast::Receiver<AuthInvalidation> {
        self.invalidations.subscribe()
    }

    pub fn epoch(&self) -> u64 {
        self.invalidation_epoch.load(Ordering::Acquire)
    }

    /// Inserts a cached session only while holding the shared invalidation read lock and
    /// verifying that `epoch()` still equals `expected_epoch`, closing the TOCTOU window where
    /// a concurrent revocation could complete between the epoch check and `cache.insert`.
    async fn insert_if_epoch(
        &self,
        token_hash: String,
        entry: CachedSession,
        expected_epoch: u64,
    ) {
        let _guard = self.invalidation_lock.read().await;
        if self.epoch() == expected_epoch {
            self.cache.insert(token_hash, entry).await;
        }
    }

    pub async fn invalidate(&self, token_hash: &str) {
        let _guard = self.invalidation_lock.write().await;
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.invalidate(token_hash).await;
        self.cache.run_pending_tasks().await;
        let _ = self.invalidations.send(AuthInvalidation::Session {
            token_hash: token_hash.to_string(),
        });
    }

    pub async fn invalidate_user(&self, user_id: UserId) {
        let _guard = self.invalidation_lock.write().await;
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self
            .cache
            .invalidate_entries_if(move |_, v| v.principal.user_id == user_id);
        self.cache.run_pending_tasks().await;
        let _ = self.invalidations.send(AuthInvalidation::User { user_id });
    }

    pub async fn invalidate_api_key(&self, api_key_id: ApiKeyId, user_id: UserId) {
        let _guard = self.invalidation_lock.write().await;
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        let _ = self.invalidations.send(AuthInvalidation::ApiKey {
            api_key_id,
            user_id,
        });
    }

    pub async fn invalidate_all(&self) {
        let _guard = self.invalidation_lock.write().await;
        self.invalidation_epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.invalidate_all();
        self.cache.run_pending_tasks().await;
        let _ = self.invalidations.send(AuthInvalidation::All);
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
    config_store: Option<ConfigStore>,
    calendar_token_lock: Arc<tokio::sync::Mutex<()>>,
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
            config_store: None,
            calendar_token_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_task_tracker(mut self, tracker: TaskTracker) -> Self {
        self.task_tracker = Some(tracker);
        self
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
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

    /// Validates password policy (>= 8 Unicode scalar values, non-blank, <= `MAX_PASSWORD_BYTES`)
    /// and hashes with Argon2id on the bounded blocking pool.
    pub async fn hash_password_for_user(&self, password: &str) -> Result<String, CoreError> {
        if password.chars().count() < 8 || password.trim().is_empty() {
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
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_USERNAME_LEN
        || trimmed.len() > MAX_USERNAME_BYTES
    {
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
    let normalized = trimmed.to_lowercase();
    if normalized.len() > MAX_EMAIL_LEN {
        return Err(CoreError::validation(
            format!("Email must be at most {MAX_EMAIL_LEN} characters"),
            Some(field),
        ));
    }
    if normalized.chars().any(char::is_whitespace) {
        return Err(CoreError::validation(
            "Email must not contain whitespace",
            Some(field),
        ));
    }
    let mut parts = normalized.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    }
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2
        || labels.iter().any(|lbl| {
            lbl.is_empty()
                || lbl.len() > 63
                || lbl.starts_with('-')
                || lbl.ends_with('-')
                || lbl.chars().any(|c| !c.is_alphanumeric() && c != '-')
        })
        || labels.last().is_none_or(|tld| tld.len() < 2)
    {
        return Err(CoreError::validation(
            "Email must be a valid email address",
            Some(field),
        ));
    }
    Ok(Some(normalized))
}

/// Canonicalizes an issuer URL or server origin stored in `user_identities.provider_issuer`.
/// Lowercases scheme and host, omits default ports (`:80` for http, `:443` for https), strips
/// trailing slashes, and drops query/fragment components.
pub(crate) fn normalize_provider_issuer(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        parsed.set_query(None);
        parsed.set_fragment(None);
        let path = parsed.path().trim_end_matches('/').to_string();
        parsed.set_path(&path);
        return parsed.as_str().trim_end_matches('/').to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

#[derive(Debug, Clone)]
pub(crate) struct AuthLoginPolicySnapshot {
    pub local_auth_enabled: bool,
    pub oidc_issuer: Option<String>,
    pub plex_usable: bool,
    pub jellyfin_issuer: Option<String>,
    pub forward_auth_enabled: bool,
}

impl AuthLoginPolicySnapshot {
    pub fn from_auth_settings(cfg: &crate::settings::AuthSettings) -> Self {
        let oidc_issuer = if cfg.oidc.enabled
            && !cfg.oidc.issuer_url.trim().is_empty()
            && !cfg.oidc.client_id.trim().is_empty()
        {
            let norm = normalize_provider_issuer(&cfg.oidc.issuer_url);
            (!norm.is_empty()).then_some(norm)
        } else {
            None
        };
        let plex_usable = cfg.plex.enabled
            && (!cfg.plex.require_server_access || !cfg.plex.allowed_machine_ids.is_empty());
        let jellyfin_issuer = if cfg.jellyfin.enabled && !cfg.jellyfin.server_url.trim().is_empty()
        {
            let norm = normalize_provider_issuer(&cfg.jellyfin.server_url);
            (!norm.is_empty()).then_some(norm)
        } else {
            None
        };
        Self {
            local_auth_enabled: cfg.local_auth_enabled,
            oidc_issuer,
            plex_usable,
            jellyfin_issuer,
            forward_auth_enabled: cfg.forward_auth.enabled,
        }
    }

    /// Returns `true` when an identity row `(provider, provider_issuer)` can actually authenticate
    /// under this auth policy (excluding disabled, unconfigured, fail-closed, or stale-issuer rows).
    pub fn identity_usable(&self, provider: &str, provider_issuer: &str) -> bool {
        if !is_login_identity_provider(provider) {
            return false;
        }
        match provider {
            "oidc" => self
                .oidc_issuer
                .as_deref()
                .is_some_and(|expected| normalize_provider_issuer(provider_issuer) == expected),
            "plex" => self.plex_usable,
            "jellyfin" => self
                .jellyfin_issuer
                .as_deref()
                .is_some_and(|expected| normalize_provider_issuer(provider_issuer) == expected),
            "forward_auth" => self.forward_auth_enabled,
            _ => false,
        }
    }
}

pub(crate) async fn load_auth_login_policy_tx<C: ConnectionTrait>(
    conn: &C,
) -> Result<AuthLoginPolicySnapshot, CoreError> {
    let row = settings::Entity::find_by_id(CONFIG_KEY_AUTH)
        .one(conn)
        .await?;
    let Some(row) = row else {
        return Ok(AuthLoginPolicySnapshot::from_auth_settings(
            &crate::settings::AuthSettings::default(),
        ));
    };
    let parsed = serde_json::from_str::<crate::settings::AuthSettings>(&row.value_text)
        .unwrap_or_default();
    Ok(AuthLoginPolicySnapshot::from_auth_settings(&parsed))
}

/// Returns `true` when `user` has at least one usable login credential (either a non-empty local
/// password while `local_auth_enabled` is true, or an active issuer-matched login identity in
/// `user_identities`, excluding `exclude_identity_id` if provided). Non-login providers such as
/// `mdblist` and stale-issuer identities never count.
pub(crate) async fn user_has_usable_login_tx<C: ConnectionTrait>(
    conn: &C,
    user: &users::Model,
    policy: &AuthLoginPolicySnapshot,
    exclude_identity_id: Option<i64>,
) -> Result<bool, CoreError> {
    if policy.local_auth_enabled
        && user
            .password_hash
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
    {
        return Ok(true);
    }
    let identities = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(&user.id))
        .all(conn)
        .await?;
    Ok(identities.into_iter().any(|ident| {
        exclude_identity_id != Some(ident.id)
            && policy.identity_usable(&ident.provider, &ident.provider_issuer)
    }))
}

/// Verifies that deleting, disabling, demoting, or locking out `target_user_id` will leave at
/// least one *other* enabled `Admin` user with a usable login method.
pub async fn ensure_not_last_admin(
    tx: &DatabaseTransaction,
    target_user_id: UserId,
) -> Result<(), CoreError> {
    let Some(admin_role) = roles::Entity::find()
        .filter(roles::Column::Name.eq(ROLE_ADMIN))
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?
    else {
        return Ok(());
    };

    let Some(target_user) = users::Entity::find_by_id(target_user_id.to_string())
        .lock_exclusive_pg(tx)
        .one(tx)
        .await?
    else {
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
    let mut other_admin_ids: Vec<String> = admin_links
        .into_iter()
        .map(|l| l.user_id)
        .filter(|uid| uid != &target_user.id)
        .collect();
    other_admin_ids.sort();
    other_admin_ids.dedup();

    if other_admin_ids.is_empty() {
        return Err(CoreError::Conflict(
            "Cannot delete, disable, or demote the last active Admin user".to_string(),
        ));
    }

    let other_active_admins = users::Entity::find()
        .filter(users::Column::Id.is_in(other_admin_ids))
        .filter(users::Column::Disabled.eq(false))
        .all(tx)
        .await?;

    let policy = load_auth_login_policy_tx(tx).await?;
    for admin_user in &other_active_admins {
        if user_has_usable_login_tx(tx, admin_user, &policy, None).await? {
            return Ok(());
        }
    }

    Err(CoreError::Conflict(
        "Cannot delete, disable, or demote the last active Admin user with a usable login method"
            .to_string(),
    ))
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
        api_key_id: None,
        session_token_hash: None,
        session_provider: None,
        session_subject: None,
        credential_expires_at: None,
        auth_epoch: 0,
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
    fn normalize_and_validate_email_enforces_lowercase_syntax_controls_and_length() {
        assert_eq!(
            normalize_and_validate_email(Some("   "), "email").unwrap(),
            None
        );
        assert_eq!(
            normalize_and_validate_email(Some(" Alice@Example.COM "), "email").unwrap(),
            Some("alice@example.com".to_string())
        );
        assert!(normalize_and_validate_email(Some("a@b.com\n"), "email").is_err());
        assert!(normalize_and_validate_email(Some("not-an-email"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice@localhost"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice..bob@example.com"), "email").is_err());
        assert!(normalize_and_validate_email(Some("alice@bad domain.com"), "email").is_err());
        let too_long = format!("{}@example.com", "a".repeat(250));
        assert!(normalize_and_validate_email(Some(&too_long), "email").is_err());
    }

    #[test]
    fn setup_request_debug_redacts_password() {
        let req = SetupRequest {
            username: "admin".to_string(),
            email: Some("admin@example.com".to_string()),
            password: "SuperSecretPassword123!".to_string(),
        };
        let rendered = format!("{req:?}");
        assert!(!rendered.contains("SuperSecretPassword123!"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn auth_principal_enforces_typed_policies() {
        let uid = UserId::new_v7();
        let mut perms = BTreeSet::new();
        perms.insert(Permission::LibraryView.as_str().to_string());
        let session_viewer = AuthPrincipal {
            user_id: uid,
            username: "viewer".to_string(),
            email: None,
            roles: vec![ROLE_VIEWER.to_string()],
            permissions: perms.clone(),
            auth_method: AuthMethod::Session,
            api_key_id: None,
            session_token_hash: Some("hash".to_string()),
            session_provider: Some("local".to_string()),
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        assert!(session_viewer.has(Permission::LibraryView));
        assert!(
            session_viewer
                .enforce(AuthPolicy::RequireAll(&[Permission::LibraryView]))
                .is_ok()
        );
        assert!(
            session_viewer
                .enforce(AuthPolicy::SessionAll(&[Permission::LibraryView]))
                .is_ok()
        );
        assert!(session_viewer.enforce(AuthPolicy::SessionAdmin).is_err());

        let api_admin = AuthPrincipal {
            user_id: uid,
            username: "admin".to_string(),
            email: None,
            roles: vec![ROLE_ADMIN.to_string()],
            permissions: ALL_PERMISSIONS.iter().map(|s| (*s).to_string()).collect(),
            auth_method: AuthMethod::ApiKey { scoped: false },
            api_key_id: Some(ApiKeyId::new(1)),
            session_token_hash: None,
            session_provider: None,
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
        };
        assert!(api_admin.enforce(AuthPolicy::SelfServiceSession).is_err());
        assert!(api_admin.enforce(AuthPolicy::SessionAdmin).is_err());
        assert!(
            api_admin
                .enforce(AuthPolicy::SessionAll(&[Permission::SystemUsers]))
                .is_err()
        );
        assert!(
            api_admin
                .enforce(AuthPolicy::RequireAll(&[Permission::SystemUsers]))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn session_store_invalidate_all_bumps_epoch_evicts_and_broadcasts() {
        let store = SessionStore::new();
        let mut rx = store.subscribe_invalidations();
        let uid = UserId::new_v7();
        let principal = AuthPrincipal {
            user_id: uid,
            username: "alice".to_string(),
            email: None,
            roles: vec!["Admin".to_string()],
            permissions: BTreeSet::new(),
            auth_method: AuthMethod::Session,
            api_key_id: None,
            session_token_hash: Some("hash-1".to_string()),
            session_provider: Some("local".to_string()),
            session_subject: None,
            credential_expires_at: None,
            auth_epoch: 0,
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
        assert_eq!(rx.recv().await.unwrap(), AuthInvalidation::All);

        store.invalidate_api_key(ApiKeyId::new(7), uid).await;
        assert_eq!(
            rx.recv().await.unwrap(),
            AuthInvalidation::ApiKey {
                api_key_id: ApiKeyId::new(7),
                user_id: uid
            }
        );

        // insert_if_epoch must accept matching epoch and reject stale epoch after invalidation.
        let fresh_epoch = store.epoch();
        let fresh_entry = CachedSession {
            principal: AuthPrincipal {
                user_id: uid,
                username: "alice".to_string(),
                email: None,
                roles: vec!["Admin".to_string()],
                permissions: BTreeSet::new(),
                auth_method: AuthMethod::Session,
                api_key_id: None,
                session_token_hash: Some("hash-2".to_string()),
                session_provider: Some("local".to_string()),
                session_subject: None,
                credential_expires_at: None,
                auth_epoch: fresh_epoch,
            },
            expires_at: Utc::now() + chrono::Duration::hours(1),
        };
        store
            .insert_if_epoch("hash-2".to_string(), fresh_entry.clone(), fresh_epoch)
            .await;
        assert!(store.cache.get("hash-2").await.is_some());

        store.invalidate_user(uid).await;
        assert!(store.cache.get("hash-2").await.is_none());
        // Attempting to re-insert using the pre-invalidation epoch must be silently dropped.
        store
            .insert_if_epoch("hash-2".to_string(), fresh_entry, fresh_epoch)
            .await;
        assert!(
            store.cache.get("hash-2").await.is_none(),
            "stale epoch insert_if_epoch must not resurrect a revoked session"
        );
    }
}
