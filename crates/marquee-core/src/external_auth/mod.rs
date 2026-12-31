//! External identity federation (OIDC, Plex OAuth PIN, Jellyfin/Emby, Forward-Auth, user grants).
//!
//! Owns external provider authentication handshakes, issuer-scoped `user_identities` resolution,
//! IdP group-to-role synchronization, and admin grant/revoke workflows.
//! Does *not* own local password/API-key auth (`auth/`), IAM user/role CRUD (`iam/`), or sidecar
//! watchlist syncing (`watchlist/`); notifies sidecars via `IdentityLifecycleHook`.
//! Invariants: all external HTTP requests run outside DB write transactions; identities for OIDC
//! and Jellyfin are scoped by `(provider, provider_issuer, provider_subject)`.

pub(crate) mod contracts;
pub(crate) mod discovery;
mod forward_auth;
mod grants;
pub(crate) mod identity;
mod jellyfin;
mod oidc;
pub(crate) mod plex;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use jsonwebtoken::jwk::JwkSet;
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use serde_json::json;

use marquee_db::DbPools;
use marquee_integrations::auth_providers::OidcHttpClient;
use marquee_integrations::http::HttpClientFactory;

use crate::auth::{AuditContext, AuthPrincipal, AuthService, record_audit_tx};
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::hooks::{IdentityLifecycleHook, UserPrivilegeGuard};
use crate::media_servers::MediaServerService;
use crate::settings::SettingsService;

pub(crate) use self::contracts::IdentityMetadata;

use self::oidc::PendingOidcState;
use self::plex::{PendingPlexLinkPin, PendingPlexLoginPin};

const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";

pub(super) const MAX_SUBJECT_LEN: usize = 255;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthProvidersSummary {
    pub local_enabled: bool,
    pub oidc_enabled: bool,
    pub oidc_display_name: Option<String>,
    pub plex_enabled: bool,
    pub jellyfin_enabled: bool,
    pub jellyfin_server_type: Option<String>,
    pub forward_auth_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalServerUserView {
    pub external_id: String,
    pub username: String,
    pub email: Option<String>,
    pub thumb: Option<String>,
    pub is_owner: bool,
    pub is_admin: bool,
    pub disabled: bool,
    pub linked_user_id: Option<String>,
    pub linked_username: Option<String>,
    pub linked_roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalLinkedUserView {
    pub provider: String,
    pub external_id: String,
    pub external_username: Option<String>,
    pub external_email: Option<String>,
    pub user_id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarqueeUserOptionView {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalAuthUsersView {
    pub server_users: Vec<ExternalServerUserView>,
    pub linked_users: Vec<ExternalLinkedUserView>,
    pub marquee_users: Vec<MarqueeUserOptionView>,
}

#[derive(Debug, Clone)]
pub struct GrantExternalUserInput {
    pub external_id: String,
    pub external_username: String,
    pub external_email: Option<String>,
    /// `"link"` or `"create"`
    pub mode: String,
    pub marquee_user_id: Option<String>,
    pub role: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OidcStartResponse {
    pub authorize_url: String,
    pub state: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DeviceOidcStartResponse {
    pub authorize_url: String,
    pub state: String,
    pub handshake_nonce: String,
}

impl std::fmt::Debug for DeviceOidcStartResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceOidcStartResponse")
            .field("authorize_url", &self.authorize_url)
            .field("state", &"[REDACTED]")
            .field("handshake_nonce", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DevicePlexStartResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
    pub poll_nonce: String,
}

impl std::fmt::Debug for DevicePlexStartResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevicePlexStartResponse")
            .field("pin_id", &self.pin_id)
            .field("code", &self.code)
            .field("auth_url", &self.auth_url)
            .field("poll_nonce", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct DevicePlexPollResponse {
    pub authorized: bool,
    pub principal: Option<AuthPrincipal>,
    pub tokens: Option<crate::auth::DeviceSessionTokens>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OidcDiscoveryTestResult {
    pub issuer: String,
    pub authorization_endpoint: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct JellyfinConnectionTestResult {
    pub server_name: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlexLoginPinResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
    /// Server-side nonce echoed only in the `HttpOnly` `marquee_plex_pin` cookie to prevent
    /// sequential `plex.tv` PIN ID hijacking. Never serialized to JSON responses.
    #[serde(skip)]
    pub poll_nonce: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlexLoginPollResponse {
    pub authorized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<AuthPrincipal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlexAccountLinkStatus {
    pub linked: bool,
    pub has_token: bool,
    pub token_stale: bool,
    pub plex_username: Option<String>,
    pub plex_email: Option<String>,
    pub token_updated_at: Option<DateTime<Utc>>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub can_remove_identity: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlexAccountLinkPollResponse {
    pub authorized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<PlexAccountLinkStatus>,
}

/// Canonical AEAD associated data for encrypting/decrypting `user_identities.access_token_enc`.
pub fn plex_identity_token_aad(identity_id: i64) -> String {
    format!("user_identities:{identity_id}:access_token")
}

pub(super) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    crate::non_empty_trimmed(raw)
}

/// Canonicalizes an issuer URL or server origin stored in `user_identities.provider_issuer`.
pub(super) fn normalize_provider_issuer(raw: &str) -> String {
    crate::auth::normalize_provider_issuer(raw)
}

#[derive(Clone)]
pub struct ExternalAuthService {
    db: DbPools,
    secret_key: Arc<SecretKey>,
    auth: AuthService,
    settings: SettingsService,
    http: HttpClientFactory,
    oidc_http: OidcHttpClient,
    config_store: Option<ConfigStore>,
    media_servers: Option<MediaServerService>,
    oidc_states: Cache<String, PendingOidcState>,
    jwks_cache: Cache<String, JwkSet>,
    plex_pins: Cache<i64, PendingPlexLoginPin>,
    plex_link_pins: Cache<i64, PendingPlexLinkPin>,
    plex_api_base: String,
    identity_hooks: Vec<Arc<dyn IdentityLifecycleHook>>,
    user_privilege_guards: Vec<Arc<dyn UserPrivilegeGuard>>,
}

impl ExternalAuthService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        auth: AuthService,
        settings: SettingsService,
        http: HttpClientFactory,
    ) -> Self {
        let oidc_http = OidcHttpClient::new(http.clone());
        Self {
            db,
            secret_key,
            auth,
            settings,
            http,
            oidc_http,
            config_store: None,
            media_servers: None,
            oidc_states: Cache::builder()
                .max_capacity(1000)
                .time_to_live(Duration::from_secs(600))
                .build(),
            jwks_cache: Cache::builder()
                .max_capacity(32)
                .time_to_live(Duration::from_secs(900))
                .build(),
            plex_pins: Cache::builder()
                .max_capacity(500)
                .time_to_live(Duration::from_secs(600))
                .build(),
            plex_link_pins: Cache::builder()
                .max_capacity(500)
                .time_to_live(Duration::from_secs(600))
                .build(),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
            identity_hooks: Vec::new(),
            user_privilege_guards: Vec::new(),
        }
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_media_servers(mut self, media_servers: MediaServerService) -> Self {
        self.media_servers = Some(media_servers);
        self
    }

    pub fn with_identity_hook(mut self, hook: Arc<dyn IdentityLifecycleHook>) -> Self {
        self.identity_hooks.push(hook);
        self
    }

    /// Registers a sidecar [`UserPrivilegeGuard`] enforcing non-RBAC privilege anti-escalation
    /// across external user grants, reassignments, and revocations.
    pub fn with_user_privilege_guard(mut self, guard: Arc<dyn UserPrivilegeGuard>) -> Self {
        self.user_privilege_guards.push(guard);
        self
    }

    /// Override the Plex API base URL (intended for integration tests using wiremock).
    pub fn with_plex_api_base(mut self, base_url: impl Into<String>) -> Self {
        self.plex_api_base = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Flushes in-flight OIDC state tokens, discovery cache, and cached JWKS keys (invoked when auth settings change).
    pub async fn clear_oidc_caches(&self) {
        self.oidc_states.invalidate_all();
        self.jwks_cache.invalidate_all();
        self.oidc_http.clear_discovery_cache();
        self.oidc_states.run_pending_tasks().await;
        self.jwks_cache.run_pending_tasks().await;
    }

    /// Returns a stable, DB-persisted client/device identifier for this Marquee instance
    /// (used for Plex `X-Plex-Client-Identifier` and Jellyfin/Emby `DeviceId`).
    pub(crate) async fn instance_client_id(&self) -> Result<String, CoreError> {
        crate::config_store::get_or_create_instance_client_id_db(
            &self.db,
            self.config_store.as_ref(),
        )
        .await
    }

    pub(super) async fn record_login_failure(
        &self,
        provider: &str,
        user_id: Option<&str>,
        audit: &AuditContext,
        reason: &str,
    ) {
        let provider = provider.to_string();
        let user_id = user_id.map(str::to_string);
        let audit = audit.clone();
        let reason = reason.to_string();
        let _ = self
            .db
            .write_tx(|tx| {
                let provider = provider.clone();
                let user_id = user_id.clone();
                let audit = audit.clone();
                let reason = reason.clone();
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        user_id.as_deref(),
                        "auth.login_failed",
                        Some(&provider),
                        audit.ip_address.as_deref(),
                        audit.user_agent.as_deref(),
                        Some(json!({ "reason": reason })),
                    )
                    .await
                })
            })
            .await;
    }

    pub async fn list_providers(&self) -> Result<AuthProvidersSummary, CoreError> {
        let cfg = self.settings.get_auth_public().await?;
        let oidc_enabled = cfg.oidc.enabled
            && !cfg.oidc.issuer_url.trim().is_empty()
            && !cfg.oidc.client_id.trim().is_empty();
        let jellyfin_enabled =
            cfg.jellyfin.enabled && !cfg.jellyfin.server_url.trim().is_empty();
        Ok(AuthProvidersSummary {
            local_enabled: cfg.local_auth_enabled,
            oidc_enabled,
            oidc_display_name: oidc_enabled.then(|| {
                non_empty_trimmed(Some(&cfg.oidc.display_name))
                    .unwrap_or("SSO")
                    .to_string()
            }),
            plex_enabled: cfg.plex.enabled,
            jellyfin_enabled,
            jellyfin_server_type: jellyfin_enabled.then(|| {
                if cfg.jellyfin.server_type.eq_ignore_ascii_case("emby") {
                    "emby".to_string()
                } else {
                    "jellyfin".to_string()
                }
            }),
            forward_auth_enabled: cfg.forward_auth.enabled,
        })
    }
}
