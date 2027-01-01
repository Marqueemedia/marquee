//! Persistent application settings service (`general`, `auth`, `automation`, `email`, `metadata`, `mobile`).
//!
//! Owns `SettingsService`, `CONFIG_KEY_*` constants, shared URL/secret validators, and re-exports
//! submodules (`general`, `auth`, `automation`, `email`, `metadata`, `mobile`, `types`).
//! Does *not* own calendar feed tokens (`crate::auth::calendar_tokens`), Cross-Seed outbox
//! delivery (`crate::importer::cross_seed`), HTTP ETag caching (`crate::http_cache`), or
//! catalog sync jobs (`crate::catalog::sync_jobs`).

mod auth;
mod auth_reconcile;
mod automation;
mod email;
mod general;
mod metadata;
mod mobile;
mod types;

use std::sync::Arc;

use marquee_integrations::http::{HttpClientFactory, validate_base_url};
use marquee_integrations::metadata::AnimeClient;
use marquee_integrations::resilience::HttpResilience;
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::config_store::ConfigStore;
use crate::error::CoreError;

pub(crate) use self::auth::check_auth_secret_origin_binding;
pub(crate) use self::auth_reconcile::{
    ensure_active_admin_has_usable_login_tx, reconcile_auth_settings_change_tx,
};
pub use self::auth::{validate_and_normalize_auth_settings, validate_forward_auth_header_name};
pub(crate) use self::automation::{
    check_automation_secret_origin_binding, sync_automation_schedules_tx,
};
pub use self::automation::validate_and_normalize_automation;
pub(crate) use self::email::check_email_secret_origin_binding;
pub use self::email::validate_and_normalize_email_settings;
pub use self::general::{
    MAX_TRUSTED_PROXIES, canonicalize_ip_net, parse_public_url_strict,
    parse_trusted_proxies_strict, validate_and_normalize_general_settings,
    validate_frame_ancestors,
};
pub(crate) use self::metadata::{IncomingMetadataSecrets, check_metadata_secret_origin_binding};
pub use self::metadata::validate_and_normalize_metadata_settings;
pub use self::mobile::{
    resolve_push_relay_token_from_env, resolve_push_relay_url_from_env,
    validate_and_normalize_mobile_settings,
};
pub use self::types::{
    AuthSecrets, AuthSettings, AuthSettingsView, AutomationSecrets, AutomationSettings,
    AutomationSettingsView, EmailSecrets, EmailSettings, EmailSettingsView, EmailTestOutcome,
    ForwardAuthConfig, GeneralSettings, JellyfinAuthConfig, MAX_UNIFIED_PUSH_ALLOWED_ORIGINS,
    MetadataSecrets, MetadataSettings, MetadataSettingsView, MobileSettings, MobileSettingsView,
    OidcPublicConfig, PlexAuthConfig, TvMazeTestOutcome, UpdateAuthSettingsInput,
    UpdateAutomationSettingsInput, UpdateEmailSettingsInput, UpdateMetadataSettingsInput,
};

pub const CONFIG_KEY_GENERAL: &str = "settings.general";
pub const CONFIG_KEY_AUTH: &str = "settings.auth";
pub const CONFIG_KEY_AUTH_SECRETS: &str = "settings.auth.secrets";
pub const CONFIG_KEY_AUTOMATION: &str = "settings.automation";
pub const CONFIG_KEY_AUTOMATION_SECRETS: &str = "settings.automation.secrets";
pub const CONFIG_KEY_METADATA: &str = "settings.metadata";
pub const CONFIG_KEY_METADATA_SECRETS: &str = "settings.metadata.secrets";
pub const CONFIG_KEY_EMAIL: &str = "settings.email";
pub const CONFIG_KEY_EMAIL_SECRETS: &str = "settings.email.secrets";
pub const CONFIG_KEY_MOBILE: &str = "settings.mobile";
pub const DEFAULT_MARQUEE_METADATA_RELAY_URL: &str = "https://metadata.getmarquee.org";

pub(super) const SCHEMA_VERSION: i32 = 1;

/// Resolves and validates the runtime metadata relay base URL from `MARQUEE_METADATA_RELAY_URL`.
/// Defaults to [`DEFAULT_MARQUEE_METADATA_RELAY_URL`] unless explicitly disabled
/// (`"disabled"`, `"none"`, `"off"`, `"false"`, `"0"`). Invalid, credential-bearing,
/// SSRF-blocked, or official upstream URLs are rejected with a redacted warning.
pub fn resolve_metadata_relay_url_from_env() -> Option<String> {
    match std::env::var("MARQUEE_METADATA_RELAY_URL") {
        Ok(raw) => {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty()
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "disabled" | "none" | "off" | "false" | "0"
                )
            {
                return None;
            }
            match validate_clean_url(trimmed, "MARQUEE_METADATA_RELAY_URL") {
                Ok(clean) => {
                    let is_official_upstream = Url::parse(&clean)
                        .ok()
                        .and_then(|u| {
                            u.host_str()
                                .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
                        })
                        .is_some_and(|h| h == "api.themoviedb.org" || h == "api4.thetvdb.com");
                    if is_official_upstream {
                        tracing::warn!(
                            relay_url = %marquee_integrations::http::redact_url_secrets(&clean),
                            "MARQUEE_METADATA_RELAY_URL cannot point directly at official TMDB/TVDB hosts; disabling metadata relay"
                        );
                        None
                    } else {
                        Some(clean.trim_end_matches('/').to_string())
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        relay_url = %marquee_integrations::http::redact_url_secrets(trimmed),
                        error = %err,
                        "Invalid MARQUEE_METADATA_RELAY_URL; disabling metadata relay"
                    );
                    None
                }
            }
        }
        Err(_) => Some(DEFAULT_MARQUEE_METADATA_RELAY_URL.to_string()),
    }
}

/// Resolves an optional static Bearer token (`MARQUEE_METADATA_RELAY_TOKEN`) for private
/// self-hosted metadata relays. Returns `None` when unset or blank so public relays remain
/// 100% keyless and send zero `Authorization` headers.
pub fn resolve_metadata_relay_token_from_env() -> Option<SecretString> {
    std::env::var("MARQUEE_METADATA_RELAY_TOKEN")
        .ok()
        .map(|raw| raw.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(SecretString::from)
}

pub(super) fn validate_clean_url(raw: &str, field: &'static str) -> Result<String, CoreError> {
    let validated =
        validate_base_url(raw, "").map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    let parsed = Url::parse(&validated)
        .map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::validation(
            format!("{field} must not contain embedded credentials"),
            Some(field),
        ));
    }
    Ok(validated)
}

/// Validates and trims an optional secret input (`""` becomes `None` to signal explicit clearing).
pub(super) fn validate_optional_secret(
    raw: &SecretString,
    field: &'static str,
    max_len: usize,
) -> Result<Option<String>, CoreError> {
    let trimmed = raw.expose_secret().trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > max_len {
        return Err(CoreError::validation(
            format!("{field} must be at most {max_len} characters"),
            Some(field),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} must not contain control characters"),
            Some(field),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

#[derive(Clone, Default)]
pub(super) struct RelayRuntimeConfig {
    pub(super) metadata_relay_url: Option<String>,
    pub(super) metadata_relay_token: Option<SecretString>,
    pub(super) push_relay_url: Option<String>,
    pub(super) push_relay_token: Option<SecretString>,
    pub(super) push_relay_url_overridden: bool,
    pub(super) push_relay_token_overridden: bool,
}

#[derive(Clone)]
pub struct SettingsService {
    pub(super) config: ConfigStore,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) shared_anime_client: AnimeClient,
    pub(super) relay: Arc<RelayRuntimeConfig>,
    pub(super) iam_lifecycle_hooks: Vec<Arc<dyn crate::hooks::IamLifecycleHook>>,
}

impl SettingsService {
    pub fn new(config: ConfigStore, http: HttpClientFactory) -> Self {
        let http_resilience = HttpResilience::new();
        let shared_anime_client = AnimeClient::new(http.clone(), "", "", "")
            .expect("default AnimeClient endpoints are valid")
            .with_resilience(http_resilience.clone());
        Self {
            config,
            http,
            http_resilience,
            shared_anime_client,
            relay: Arc::new(RelayRuntimeConfig::default()),
            iam_lifecycle_hooks: Vec::new(),
        }
    }

    pub fn with_iam_lifecycle_hook(
        mut self,
        hook: Arc<dyn crate::hooks::IamLifecycleHook>,
    ) -> Self {
        self.iam_lifecycle_hooks.push(hook);
        self
    }

    pub(crate) fn config_store(&self) -> ConfigStore {
        self.config.clone()
    }

    pub fn with_http_resilience(mut self, resilience: HttpResilience) -> Self {
        self.shared_anime_client = AnimeClient::new(self.http.clone(), "", "", "")
            .expect("default AnimeClient endpoints are valid")
            .with_resilience(resilience.clone());
        self.http_resilience = resilience;
        self
    }

    pub fn with_metadata_relay_url(mut self, relay_url: Option<String>) -> Self {
        let clean = relay_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        let relay = Arc::make_mut(&mut self.relay);
        relay.metadata_relay_url = clean.clone();
        if !relay.push_relay_url_overridden {
            relay.push_relay_url = clean;
        }
        self
    }

    /// Attaches an optional static Bearer token (`MARQUEE_METADATA_RELAY_TOKEN`) for requests
    /// sent to the built-in `metadata_relay_url` (never forwarded to arbitrary custom base URLs).
    pub fn with_metadata_relay_token(mut self, token: Option<SecretString>) -> Self {
        let clean = token.filter(|t| !t.expose_secret().trim().is_empty());
        let relay = Arc::make_mut(&mut self.relay);
        relay.metadata_relay_token = clean.clone();
        if !relay.push_relay_token_overridden
            && relay.push_relay_url == relay.metadata_relay_url
        {
            relay.push_relay_token = clean;
        }
        self
    }

    pub fn with_push_relay_url(mut self, relay_url: Option<String>) -> Self {
        let clean = relay_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());
        let relay = Arc::make_mut(&mut self.relay);
        relay.push_relay_url = clean;
        relay.push_relay_url_overridden = true;
        if !relay.push_relay_token_overridden
            && relay.push_relay_url != relay.metadata_relay_url
        {
            relay.push_relay_token = None;
        }
        self
    }

    pub fn with_push_relay_token(mut self, token: Option<SecretString>) -> Self {
        let clean = token.filter(|t| !t.expose_secret().trim().is_empty());
        let relay = Arc::make_mut(&mut self.relay);
        relay.push_relay_token = clean;
        relay.push_relay_token_overridden = true;
        self
    }

    pub fn metadata_relay_url(&self) -> Option<&str> {
        self.relay.metadata_relay_url.as_deref()
    }

    pub fn has_metadata_relay_token(&self) -> bool {
        self.relay.metadata_relay_token.is_some()
    }

    pub fn push_relay_url(&self) -> Option<&str> {
        self.relay.push_relay_url.as_deref()
    }

    pub fn push_relay_token(&self) -> Option<SecretString> {
        self.relay.push_relay_token.clone()
    }

    pub fn has_push_relay_token(&self) -> bool {
        self.relay.push_relay_token.is_some()
    }

    /// Returns the persistent per-instance client identifier (used as `X-Plex-Client-Identifier`),
    /// generating and persisting one on first call via `ConfigStore`.
    pub async fn instance_client_id(&self) -> Result<String, CoreError> {
        self.config.get_or_create_instance_client_id().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_clean_url_rejects_embedded_credentials() {
        assert!(validate_clean_url("https://user:secret@example.com", "public_url").is_err());
        assert_eq!(
            validate_clean_url("https://example.com/marquee/", "public_url").unwrap(),
            "https://example.com/marquee"
        );
    }
}
