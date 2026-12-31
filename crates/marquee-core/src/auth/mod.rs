//! Core authentication service facade, DTOs, and Argon2id worker pool.
//!
//! Owns `SetupRequest`, `ApiKeySummary`, `AuditContext`, `AuthService`, and bounded blocking
//! Argon2id hashing/verification; re-exports `auth::{principal, session_store, validation,
//! lockout, sessions, local_login, passwords, calendar_tokens}` so callers import from `auth::`.
//! Does *not* own IAM user/role CRUD (`iam/`) or external IdP handshakes (`external_auth/`).
//! Invariants: `SetupRequest.password` is wrapped in `SecretString`; Argon2id never runs inside
//! DB write transactions; internal Argon2 failures map to `CoreError::Internal`.

mod api_keys;
mod audit;
mod calendar_tokens;
mod device_sessions;
mod local_login;
mod lockout;
mod passwords;
mod principal;
mod session_store;
mod sessions;
mod validation;

pub use calendar_tokens::CONFIG_KEY_CALENDAR_FEED_TOKEN;
pub use device_sessions::{
    DEVICE_ACCESS_TOKEN_PREFIX, DEVICE_REFRESH_TOKEN_PREFIX, DeviceCodePollOutcome,
    DeviceCodeResult, DeviceSessionMeta, DeviceSessionTokens, PairingQrResult,
};
pub use lockout::{ensure_not_last_admin, ensure_not_last_admin_with_proxy};
pub(crate) use lockout::{
    AuthLoginPolicySnapshot, load_auth_login_policy_tx, user_has_usable_login_tx,
};
pub use marquee_domain::permissions::{
    ALL_PERMISSIONS, AuthPolicy, LOGIN_IDENTITY_PROVIDERS, Permission, ROLE_ADMIN, ROLE_MODERATOR,
    ROLE_REQUESTER, ROLE_USER, ROLE_VIEWER, is_login_identity_provider,
};
pub use principal::{ActorContext, AuthMethod, AuthPrincipal};
pub(crate) use principal::load_principal_conn;
pub use session_store::{AuthInvalidation, SessionStore};
pub(crate) use session_store::CachedSession;
pub(crate) use local_login::find_user_by_username_ci;
pub(crate) use audit::record_audit_tx;
pub(crate) use validation::{
    normalize_and_validate_email, normalize_provider_issuer, validate_username,
};

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use moka::future::Cache;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;
use zeroize::Zeroizing;

use marquee_db::DbPools;
use marquee_domain::ApiKeyId;

use crate::config_store::ConfigStore;
use crate::crypto::{MAX_PASSWORD_BYTES, hash_password, verify_password};
use crate::error::CoreError;

const MAX_PASSWORD_CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct SetupRequest {
    pub username: String,
    pub email: Option<String>,
    pub password: SecretString,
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

struct AuthTouchCaches {
    api_keys: Cache<i64, ()>,
    device_sessions: Cache<String, ()>,
}

#[derive(Clone)]
pub struct AuthService {
    db: DbPools,
    sessions: SessionStore,
    touch_caches: Arc<AuthTouchCaches>,
    password_semaphore: Arc<Semaphore>,
    task_tracker: Option<TaskTracker>,
    config_store: Option<ConfigStore>,
    calendar_token_lock: Arc<tokio::sync::Mutex<()>>,
    env_trusted_proxies_configured: Arc<AtomicBool>,
}

impl AuthService {
    pub fn new(db: DbPools) -> Self {
        Self {
            db,
            sessions: SessionStore::new(),
            touch_caches: Arc::new(AuthTouchCaches {
                api_keys: Cache::builder()
                    .max_capacity(4096)
                    .time_to_live(Duration::from_secs(300))
                    .build(),
                device_sessions: Cache::builder()
                    .max_capacity(4096)
                    .time_to_live(Duration::from_secs(300))
                    .build(),
            }),
            password_semaphore: Arc::new(Semaphore::new(MAX_PASSWORD_CONCURRENCY)),
            task_tracker: None,
            config_store: None,
            calendar_token_lock: Arc::new(tokio::sync::Mutex::new(())),
            env_trusted_proxies_configured: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Records whether `TRUSTED_PROXIES` environment fallback is configured on the host server
    /// so usable-login lockout checks know whether Forward-Auth can actually accept logins.
    pub fn set_env_trusted_proxies_configured(&self, configured: bool) {
        self.env_trusted_proxies_configured
            .store(configured, Ordering::Release);
    }

    pub fn env_trusted_proxies_configured(&self) -> bool {
        self.env_trusted_proxies_configured.load(Ordering::Acquire)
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
            .map_err(CoreError::Internal)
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

    pub(crate) async fn hash_secret_password_for_user(
        &self,
        password: &SecretString,
    ) -> Result<String, CoreError> {
        self.hash_password_for_user(password.expose_secret()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_request_debug_redacts_password() {
        let req = SetupRequest {
            username: "admin".to_string(),
            email: Some("admin@example.com".to_string()),
            password: SecretString::from("SuperSecretPassword123!".to_string()),
        };
        let rendered = format!("{req:?}");
        assert!(!rendered.contains("SuperSecretPassword123!"));
        assert!(rendered.contains("[REDACTED]"));
    }
}
