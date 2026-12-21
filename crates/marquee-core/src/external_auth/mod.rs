//! External identity federation (OIDC, Plex OAuth PIN, Jellyfin/Emby, Forward-Auth, user grants).
//!
//! Owns external provider authentication handshakes, issuer-scoped `user_identities` resolution,
//! IdP group-to-role synchronization, and admin grant/revoke workflows.
//! Does *not* own local password/API-key auth (`auth/`), IAM user/role CRUD (`iam/`), or sidecar
//! watchlist syncing (`watchlist/`); notifies sidecars via `IdentityLifecycleHook`.
//! Invariants: all external HTTP requests run outside DB write transactions; identities for OIDC
//! and Jellyfin are scoped by `(provider, provider_issuer, provider_subject)`.

pub(crate) mod contracts;
mod discovery;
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
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use marquee_db::{DbPools, entities::settings as settings_entity};
use marquee_integrations::http::HttpClientFactory;

use crate::auth::{AuditContext, AuthPrincipal, AuthService, record_audit_tx};
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::hooks::IdentityLifecycleHook;
use crate::media_servers::MediaServerService;
use crate::settings::SettingsService;

pub(crate) use self::contracts::IdentityMetadata;

use self::oidc::PendingOidcState;
use self::plex::{PendingPlexLinkPin, PendingPlexLoginPin};

const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";
const INSTANCE_CLIENT_ID_SETTING_KEY: &str = "auth.plex_client_id";

pub(super) const MAX_SUBJECT_LEN: usize = 255;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthProvidersSummary {
    pub local_enabled: bool,
    pub oidc_enabled: bool,
    pub oidc_display_name: Option<String>,
    pub plex_enabled: bool,
    pub jellyfin_enabled: bool,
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
    config_store: Option<ConfigStore>,
    media_servers: Option<MediaServerService>,
    oidc_states: Cache<String, PendingOidcState>,
    jwks_cache: Cache<String, JwkSet>,
    plex_pins: Cache<i64, PendingPlexLoginPin>,
    plex_link_pins: Cache<i64, PendingPlexLinkPin>,
    instance_client_id_cache: Cache<(), String>,
    plex_api_base: String,
    identity_hooks: Vec<Arc<dyn IdentityLifecycleHook>>,
}

impl ExternalAuthService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        auth: AuthService,
        settings: SettingsService,
        http: HttpClientFactory,
    ) -> Self {
        Self {
            db,
            secret_key,
            auth,
            settings,
            http,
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
            instance_client_id_cache: Cache::builder()
                .max_capacity(1)
                .time_to_live(Duration::from_secs(300))
                .build(),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
            identity_hooks: Vec::new(),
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

    /// Override the Plex API base URL (intended for integration tests using wiremock).
    pub fn with_plex_api_base(mut self, base_url: impl Into<String>) -> Self {
        self.plex_api_base = base_url.into().trim_end_matches('/').to_string();
        self
    }

    /// Flushes in-flight OIDC state tokens and cached JWKS keys (invoked when auth settings change).
    pub async fn clear_oidc_caches(&self) {
        self.oidc_states.invalidate_all();
        self.jwks_cache.invalidate_all();
        self.oidc_states.run_pending_tasks().await;
        self.jwks_cache.run_pending_tasks().await;
    }

    /// Returns a stable, DB-persisted client/device identifier for this Marquee instance
    /// (used for Plex `X-Plex-Client-Identifier` and Jellyfin/Emby `DeviceId`).
    pub(crate) async fn instance_client_id(&self) -> Result<String, CoreError> {
        if let Some(cached) = self.instance_client_id_cache.get(&()).await {
            return Ok(cached);
        }
        if let Some(row) = settings_entity::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
            .one(self.db.read().conn())
            .await?
        {
            let trimmed = row.value_text.trim();
            if !trimmed.is_empty() {
                let id = trimmed.to_string();
                self.instance_client_id_cache.insert((), id.clone()).await;
                return Ok(id);
            }
        }

        let generated = format!("marquee-auth-{}", Uuid::new_v4());
        let now = Utc::now().fixed_offset();
        let stored = self
            .db
            .write_tx(|tx| {
                let generated = generated.clone();
                Box::pin(async move {
                    if let Some(row) =
                        settings_entity::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
                            .one(tx)
                            .await?
                    {
                        let trimmed = row.value_text.trim();
                        if !trimmed.is_empty() {
                            return Ok::<String, CoreError>(trimmed.to_string());
                        }
                        let mut active: settings_entity::ActiveModel = row.into();
                        active.value_text = Set(generated.clone());
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                        return Ok(generated);
                    }

                    match settings_entity::Entity::insert(settings_entity::ActiveModel {
                        key: Set(INSTANCE_CLIENT_ID_SETTING_KEY.to_string()),
                        schema_version: Set(1),
                        value_text: Set(generated.clone()),
                        encrypted: Set(false),
                        updated_at: Set(now),
                    })
                    .on_conflict(
                        sea_orm::sea_query::OnConflict::column(settings_entity::Column::Key)
                            .do_nothing()
                            .to_owned(),
                    )
                    .exec(tx)
                    .await
                    {
                        Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
                        Err(err) => return Err(CoreError::from(err)),
                    }

                    if let Some(row) =
                        settings_entity::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
                            .one(tx)
                            .await?
                    {
                        let trimmed = row.value_text.trim();
                        if !trimmed.is_empty() {
                            return Ok(trimmed.to_string());
                        }
                    }
                    Ok(generated)
                })
            })
            .await?;

        if let Some(ref store) = self.config_store {
            store.invalidate_all();
        }
        self.instance_client_id_cache
            .insert((), stored.clone())
            .await;
        Ok(stored)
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
        let cfg = self.settings.get_auth().await?.settings;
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
            forward_auth_enabled: cfg.forward_auth.enabled,
        })
    }
}
