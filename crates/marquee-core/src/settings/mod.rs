//! Persistent application settings service (`general`, `auth`, `automation`, `email`, `metadata`).
//!
//! Owns validation, secret separation, and `ConfigStore` persistence for core settings domains.
//! Does *not* own calendar feed tokens (`crate::auth::calendar_tokens`), Cross-Seed outbox
//! delivery (`crate::importer::cross_seed`), HTTP ETag caching (`crate::http_cache`), or
//! catalog sync jobs (`crate::catalog::sync_jobs`).

mod email;
mod metadata;
mod types;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use chrono::{Duration, Utc};
use marquee_db::entities::{job_schedules, roles, user_roles, users};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};
use marquee_integrations::http::{HttpClientFactory, same_url_origin, validate_base_url};
use marquee_integrations::metadata::AnimeClient;
use marquee_integrations::resilience::HttpResilience;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::{ExposeSecret, SecretString};
use url::Url;

use crate::config_store::ConfigStore;
use crate::error::CoreError;

pub use self::email::validate_and_normalize_email_settings;
pub use self::types::{
    AuthSecrets, AuthSettings, AuthSettingsView, AutomationSecrets, AutomationSettings,
    AutomationSettingsView, EmailSecrets, EmailSettings, EmailSettingsView, EmailTestOutcome,
    ForwardAuthConfig, GeneralSettings, JellyfinAuthConfig, MetadataSecrets, MetadataSettings,
    MetadataSettingsView, OidcPublicConfig, PlexAuthConfig, TvMazeTestOutcome,
    UpdateAuthSettingsInput, UpdateAutomationSettingsInput, UpdateEmailSettingsInput,
    UpdateMetadataSettingsInput,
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
pub const DEFAULT_MARQUEE_METADATA_RELAY_URL: &str = "https://metadata.getmarquee.org";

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
                        .and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()))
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

pub(super) const SCHEMA_VERSION: i32 = 1;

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

fn validate_and_normalize_automation(input: &mut AutomationSettings) -> Result<(), CoreError> {
    if input.rss_sync_interval_minutes < 5 || input.rss_sync_interval_minutes > 1440 {
        return Err(CoreError::validation(
            "rss_sync_interval_minutes must be between 5 and 1440",
            Some("rss_sync_interval_minutes"),
        ));
    }
    if input.missing_upgrade_sweep_interval_minutes < 15
        || input.missing_upgrade_sweep_interval_minutes > 10_080
    {
        return Err(CoreError::validation(
            "missing_upgrade_sweep_interval_minutes must be between 15 and 10080",
            Some("missing_upgrade_sweep_interval_minutes"),
        ));
    }
    if input.cdh_interval_seconds < 15 || input.cdh_interval_seconds > 3600 {
        return Err(CoreError::validation(
            "cdh_interval_seconds must be between 15 and 3600",
            Some("cdh_interval_seconds"),
        ));
    }
    if input.max_concurrent_downloads < 0 || input.max_concurrent_downloads > 100 {
        return Err(CoreError::validation(
            "max_concurrent_downloads must be between 0 (unlimited) and 100",
            Some("max_concurrent_downloads"),
        ));
    }
    if input.max_stalled_mins < 1 || input.max_stalled_mins > 43_200 {
        return Err(CoreError::validation(
            "max_stalled_mins must be between 1 and 43200",
            Some("max_stalled_mins"),
        ));
    }
    if input.max_metadata_mins < 1 || input.max_metadata_mins > 10_080 {
        return Err(CoreError::validation(
            "max_metadata_mins must be between 1 and 10080",
            Some("max_metadata_mins"),
        ));
    }
    if input.min_download_speed_kbps < 0 || input.min_download_speed_kbps > 1_000_000 {
        return Err(CoreError::validation(
            "min_download_speed_kbps must be between 0 and 1000000",
            Some("min_download_speed_kbps"),
        ));
    }
    if input.max_download_eta_hours < 0 || input.max_download_eta_hours > 720 {
        return Err(CoreError::validation(
            "max_download_eta_hours must be between 0 and 720",
            Some("max_download_eta_hours"),
        ));
    }
    if input.stalled_max_progress_pct < 0 || input.stalled_max_progress_pct > 100 {
        return Err(CoreError::validation(
            "stalled_max_progress_pct must be between 0 and 100",
            Some("stalled_max_progress_pct"),
        ));
    }
    if input.sweep_batch_size < 1 || input.sweep_batch_size > 500 {
        return Err(CoreError::validation(
            "sweep_batch_size must be between 1 and 500",
            Some("sweep_batch_size"),
        ));
    }
    if input.sweep_cooldown_hours < 0 || input.sweep_cooldown_hours > 720 {
        return Err(CoreError::validation(
            "sweep_cooldown_hours must be between 0 and 720",
            Some("sweep_cooldown_hours"),
        ));
    }
    if input.max_auto_grabs_per_hour < 0 || input.max_auto_grabs_per_hour > 1_000 {
        return Err(CoreError::validation(
            "max_auto_grabs_per_hour must be between 0 and 1000",
            Some("max_auto_grabs_per_hour"),
        ));
    }
    if !(0..=100_000).contains(&input.seadex_preferred_bonus) {
        return Err(CoreError::validation(
            "seadex_preferred_bonus must be between 0 and 100000",
            Some("seadex_preferred_bonus"),
        ));
    }
    if !(0..=100_000).contains(&input.seadex_best_bonus) {
        return Err(CoreError::validation(
            "seadex_best_bonus must be between 0 and 100000",
            Some("seadex_best_bonus"),
        ));
    }
    if let Some(ratio) = input.default_seed_ratio_limit
        && (!ratio.is_finite() || !(0.0..=1_000.0).contains(&ratio))
    {
        return Err(CoreError::validation(
            "default_seed_ratio_limit must be a finite number between 0 and 1000",
            Some("default_seed_ratio_limit"),
        ));
    }
    if let Some(mins) = input.default_seed_time_limit_mins
        && !(0..=525_600).contains(&mins)
    {
        return Err(CoreError::validation(
            "default_seed_time_limit_mins must be between 0 and 525600",
            Some("default_seed_time_limit_mins"),
        ));
    }
    let normalized_proto = input.protocol_preference.trim().to_ascii_lowercase();
    input.protocol_preference = match normalized_proto.as_str() {
        "" | "none" => "none".to_string(),
        "prefer_usenet" | "usenet" => "prefer_usenet".to_string(),
        "prefer_torrent" | "torrent" => "prefer_torrent".to_string(),
        other => {
            return Err(CoreError::validation(
                format!(
                    "Invalid protocol_preference '{other}'; expected none, prefer_usenet, or prefer_torrent"
                ),
                Some("protocol_preference"),
            ));
        }
    };
    if let Some(ref url) = input.cross_seed_webhook_url {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            input.cross_seed_webhook_url = None;
        } else {
            input.cross_seed_webhook_url =
                Some(validate_clean_url(trimmed, "cross_seed_webhook_url")?);
        }
    }
    Ok(())
}

fn normalize_group_role_map(map: BTreeMap<String, String>) -> BTreeMap<String, String> {
    map.into_iter()
        .filter_map(|(k, v)| {
            let key = k.trim().to_string();
            (!key.is_empty()).then(|| (key, v.trim().to_string()))
        })
        .collect()
}

#[derive(Clone)]
pub struct SettingsService {
    pub(super) config: ConfigStore,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) shared_anime_client: AnimeClient,
    pub(super) metadata_relay_url: Arc<Option<String>>,
    pub(super) metadata_relay_token: Arc<Option<SecretString>>,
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
            metadata_relay_url: Arc::new(None),
            metadata_relay_token: Arc::new(None),
        }
    }

    pub fn with_http_resilience(mut self, resilience: HttpResilience) -> Self {
        self.shared_anime_client = AnimeClient::new(self.http.clone(), "", "", "")
            .expect("default AnimeClient endpoints are valid")
            .with_resilience(resilience.clone());
        self.http_resilience = resilience;
        self
    }

    pub fn with_metadata_relay_url(mut self, relay_url: Option<String>) -> Self {
        self.metadata_relay_url = Arc::new(
            relay_url
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty()),
        );
        self
    }

    /// Attaches an optional static Bearer token (`MARQUEE_METADATA_RELAY_TOKEN`) for requests
    /// sent to the built-in `metadata_relay_url` (never forwarded to arbitrary custom base URLs).
    pub fn with_metadata_relay_token(mut self, token: Option<SecretString>) -> Self {
        self.metadata_relay_token = Arc::new(
            token.filter(|t| !t.expose_secret().trim().is_empty()),
        );
        self
    }

    pub fn metadata_relay_url(&self) -> Option<&str> {
        self.metadata_relay_url.as_deref()
    }

    pub fn has_metadata_relay_token(&self) -> bool {
        self.metadata_relay_token.is_some()
    }

    /// Returns the persistent per-instance client identifier (used as `X-Plex-Client-Identifier`),
    /// generating and persisting one on first call via `ConfigStore`.
    pub async fn instance_client_id(&self) -> Result<String, CoreError> {
        self.config.get_or_create_instance_client_id().await
    }

    pub async fn get_general_saved(&self) -> Result<Option<GeneralSettings>, CoreError> {
        Ok(self
            .config
            .get_json::<GeneralSettings>(CONFIG_KEY_GENERAL)
            .await?
            .map(|(_, v)| v))
    }

    pub async fn get_general(&self) -> Result<GeneralSettings, CoreError> {
        Ok(self.get_general_saved().await?.unwrap_or_default())
    }

    pub async fn update_general(
        &self,
        mut input: GeneralSettings,
    ) -> Result<GeneralSettings, CoreError> {
        if input.instance_name.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Instance name must not contain control characters",
                Some("instance_name"),
            ));
        }
        input.instance_name = input.instance_name.trim().to_string();
        if input.instance_name.is_empty() || input.instance_name.len() > 128 {
            return Err(CoreError::validation(
                "Instance name must be between 1 and 128 characters",
                Some("instance_name"),
            ));
        }
        input.public_url = input.public_url.trim().trim_end_matches('/').to_string();
        if !input.public_url.is_empty() {
            input.public_url = validate_clean_url(&input.public_url, "public_url")?;
        }
        input.timezone = input.timezone.trim().to_string();
        if input.timezone.is_empty() {
            input.timezone = "UTC".to_string();
        }
        if input.timezone.len() > 64 || input.timezone.chars().any(char::is_control) {
            return Err(CoreError::validation("Invalid timezone", Some("timezone")));
        }
        input.language = input.language.trim().to_string();
        if input.language.is_empty() {
            input.language = "en".to_string();
        }
        if input.language.len() > 32 || input.language.chars().any(char::is_control) {
            return Err(CoreError::validation("Invalid language", Some("language")));
        }
        input.log_level = match input.log_level.trim().to_ascii_lowercase().as_str() {
            "trace" => "trace".to_string(),
            "debug" => "debug".to_string(),
            "info" | "" => "info".to_string(),
            "warn" | "warning" => "warn".to_string(),
            "error" => "error".to_string(),
            other => {
                return Err(CoreError::validation(
                    format!(
                        "Invalid log level '{other}'; expected one of trace, debug, info, warn, error"
                    ),
                    Some("log_level"),
                ));
            }
        };
        input.update_branch = if input.update_branch.trim().is_empty() {
            GeneralSettings::default().update_branch
        } else {
            marquee_integrations::validate_update_branch(&input.update_branch)
                .map_err(|msg| CoreError::validation(msg, Some("update_branch")))?
        };
        self.config
            .set_json(CONFIG_KEY_GENERAL, &input, SCHEMA_VERSION)
            .await?;
        Ok(input)
    }

    /// Updates only the configured GitHub update-check branch in `GeneralSettings`.
    pub async fn update_update_branch(&self, branch: &str) -> Result<String, CoreError> {
        let normalized = marquee_integrations::validate_update_branch(branch)
            .map_err(|msg| CoreError::validation(msg, Some("branch")))?;
        let mut general = self.get_general().await?;
        general.update_branch = normalized.clone();
        self.config
            .set_json(CONFIG_KEY_GENERAL, &general, SCHEMA_VERSION)
            .await?;
        Ok(normalized)
    }

    pub async fn get_auth_secrets(&self) -> Result<AuthSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<AuthSecrets>(CONFIG_KEY_AUTH_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    /// Loads public (non-secret) auth settings without decrypting `CONFIG_KEY_AUTH_SECRETS`.
    pub async fn get_auth_public(&self) -> Result<AuthSettings, CoreError> {
        Ok(self
            .config
            .get_json::<AuthSettings>(CONFIG_KEY_AUTH)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_auth(&self) -> Result<AuthSettingsView, CoreError> {
        let settings = self.get_auth_public().await?;
        let secrets = self.get_auth_secrets().await?;
        Ok(AuthSettingsView {
            settings,
            has_oidc_client_secret: secrets
                .oidc_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
    }

    pub async fn update_auth(
        &self,
        input: UpdateAuthSettingsInput,
    ) -> Result<AuthSettingsView, CoreError> {
        self.update_auth_for_actor_context(input, None, None).await
    }

    pub async fn update_auth_for_actor(
        &self,
        input: UpdateAuthSettingsInput,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<AuthSettingsView, CoreError> {
        self.update_auth_for_actor_context(input, None, actor_permissions)
            .await
    }

    pub async fn update_auth_for_actor_context(
        &self,
        input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<AuthSettingsView, CoreError> {
        let (view, _) = self
            .update_auth_for_actor_context_with_revocation(input, actor_id, actor_permissions)
            .await?;
        Ok(view)
    }

    /// Updates auth settings atomically inside `write_tx`. Returns `(view, forward_auth_revoked)`
    /// where `forward_auth_revoked` is `true` when existing `forward_auth` DB sessions were
    /// deleted (caller must invalidate `SessionStore` post-commit).
    pub async fn update_auth_for_actor_context_with_revocation(
        &self,
        mut input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
    ) -> Result<(AuthSettingsView, bool), CoreError> {
        if input.settings.session_lifetime_days < 1 || input.settings.session_lifetime_days > 365 {
            return Err(CoreError::validation(
                "session_lifetime_days must be between 1 and 365",
                Some("session_lifetime_days"),
            ));
        }

        input.settings.oidc.display_name = input.settings.oidc.display_name.trim().to_string();
        input.settings.oidc.client_id = input.settings.oidc.client_id.trim().to_string();
        input.settings.oidc.group_claim = input.settings.oidc.group_claim.trim().to_string();
        input.settings.oidc.default_role = input.settings.oidc.default_role.trim().to_string();
        input.settings.oidc.group_role_map =
            normalize_group_role_map(input.settings.oidc.group_role_map);
        if input.settings.oidc.group_role_map.len() > 128 {
            return Err(CoreError::validation(
                "oidc.group_role_map cannot exceed 128 entries",
                Some("oidc.group_role_map"),
            ));
        }
        if !input.settings.oidc.issuer_url.trim().is_empty() {
            input.settings.oidc.issuer_url =
                validate_clean_url(input.settings.oidc.issuer_url.trim(), "oidc.issuer_url")?;
        } else {
            input.settings.oidc.issuer_url.clear();
        }

        input.settings.plex.default_role = input.settings.plex.default_role.trim().to_string();
        input.settings.plex.allowed_machine_ids = input
            .settings
            .plex
            .allowed_machine_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if input.settings.plex.allowed_machine_ids.len() > 128 {
            return Err(CoreError::validation(
                "plex.allowed_machine_ids cannot exceed 128 entries",
                Some("plex.allowed_machine_ids"),
            ));
        }

        input.settings.jellyfin.default_role =
            input.settings.jellyfin.default_role.trim().to_string();
        if !input.settings.jellyfin.server_url.trim().is_empty() {
            input.settings.jellyfin.server_url = validate_clean_url(
                input.settings.jellyfin.server_url.trim(),
                "jellyfin.server_url",
            )?;
        } else {
            input.settings.jellyfin.server_url.clear();
        }

        input.settings.jellyfin.server_type = input
            .settings
            .jellyfin
            .server_type
            .trim()
            .to_ascii_lowercase();
        if input.settings.jellyfin.server_type.is_empty() {
            input.settings.jellyfin.server_type = "jellyfin".to_string();
        }
        if !matches!(input.settings.jellyfin.server_type.as_str(), "jellyfin" | "emby") {
            return Err(CoreError::validation(
                "jellyfin.server_type must be 'jellyfin' or 'emby'",
                Some("jellyfin.server_type"),
            ));
        }

        input.settings.forward_auth.preset = input
            .settings
            .forward_auth
            .preset
            .trim()
            .to_ascii_lowercase();
        if input.settings.forward_auth.preset.is_empty() {
            input.settings.forward_auth.preset = "custom".to_string();
        }
        if !matches!(
            input.settings.forward_auth.preset.as_str(),
            "authelia" | "authentik" | "pangolin" | "tailscale" | "cloudflare" | "custom"
        ) {
            return Err(CoreError::validation(
                "forward_auth.preset must be one of authelia, authentik, pangolin, tailscale, cloudflare, or custom",
                Some("forward_auth.preset"),
            ));
        }
        input.settings.forward_auth.user_header =
            input.settings.forward_auth.user_header.trim().to_string();
        input.settings.forward_auth.email_header =
            input.settings.forward_auth.email_header.trim().to_string();
        input.settings.forward_auth.groups_header =
            input.settings.forward_auth.groups_header.trim().to_string();
        if !input.settings.forward_auth.user_header.is_empty() {
            validate_forward_auth_header_name(
                &input.settings.forward_auth.user_header,
                "forward_auth.user_header",
            )?;
        }
        if !input.settings.forward_auth.email_header.is_empty() {
            validate_forward_auth_header_name(
                &input.settings.forward_auth.email_header,
                "forward_auth.email_header",
            )?;
        }
        if !input.settings.forward_auth.groups_header.is_empty() {
            validate_forward_auth_header_name(
                &input.settings.forward_auth.groups_header,
                "forward_auth.groups_header",
            )?;
        }
        input.settings.forward_auth.default_role =
            input.settings.forward_auth.default_role.trim().to_string();
        input.settings.forward_auth.group_role_map =
            normalize_group_role_map(input.settings.forward_auth.group_role_map);
        if input.settings.forward_auth.group_role_map.len() > 128 {
            return Err(CoreError::validation(
                "forward_auth.group_role_map cannot exceed 128 entries",
                Some("forward_auth.group_role_map"),
            ));
        }
        if input.settings.forward_auth.enabled
            && input.settings.forward_auth.preset == "custom"
            && input.settings.forward_auth.user_header.is_empty()
        {
            return Err(CoreError::validation(
                "forward_auth.user_header is required when preset is 'custom'",
                Some("forward_auth.user_header"),
            ));
        }

        // Prevent administrative lockout: cannot disable local auth unless at least one external
        // provider is enabled and minimally configured.
        let has_external = (input.settings.oidc.enabled
            && !input.settings.oidc.issuer_url.is_empty()
            && !input.settings.oidc.client_id.is_empty())
            || input.settings.plex.enabled
            || (input.settings.jellyfin.enabled && !input.settings.jellyfin.server_url.is_empty())
            || input.settings.forward_auth.enabled;
        if !input.settings.local_auth_enabled && !has_external {
            return Err(CoreError::validation(
                "Cannot disable local authentication when no external authentication provider is enabled",
                Some("local_auth_enabled"),
            ));
        }

        // Batch-validate every configured default_role and group_role_map target in a single query.
        let mut role_checks: Vec<(&'static str, &str)> = vec![
            ("oidc.default_role", &input.settings.oidc.default_role),
            ("plex.default_role", &input.settings.plex.default_role),
            (
                "jellyfin.default_role",
                &input.settings.jellyfin.default_role,
            ),
            (
                "forward_auth.default_role",
                &input.settings.forward_auth.default_role,
            ),
        ];
        for role_name in input.settings.oidc.group_role_map.values() {
            role_checks.push(("oidc.group_role_map", role_name.as_str()));
        }
        for role_name in input.settings.forward_auth.group_role_map.values() {
            role_checks.push(("forward_auth.group_role_map", role_name.as_str()));
        }
        for (field, role_name) in &role_checks {
            if role_name.is_empty() {
                return Err(CoreError::validation(
                    "Role name must not be empty",
                    Some(*field),
                ));
            }
        }
        let owned_role_checks: Vec<(String, String)> = role_checks
            .iter()
            .map(|(field, name)| ((*field).to_string(), (*name).to_string()))
            .collect();
        let unique_role_names: Vec<String> = owned_role_checks
            .iter()
            .map(|(_, name)| name.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let next_settings = input.settings;
        let incoming_secret = input.oidc_client_secret;
        let actor_perms_cap = actor_permissions.cloned();
        let config_store = self.config.clone();

        // Execute live actor authorization, role existence/anti-escalation, last-Admin lockout
        // verification, OIDC secret-origin verification, forward-auth revocation, and settings
        // writes atomically in `write_tx`.
        let (has_oidc_client_secret, secret_changed, forward_auth_revoked) = self
            .config
            .db()
            .write_tx(|tx| {
                let owned_role_checks = owned_role_checks.clone();
                let unique_role_names = unique_role_names.clone();
                let next_settings = next_settings.clone();
                let incoming_secret = incoming_secret.clone();
                let actor_perms_cap = actor_perms_cap.clone();
                let config_store = config_store.clone();
                Box::pin(async move {
                    // Canonical PG lock order: Admin role -> settings(auth).
                    let admin_role = crate::iam::anti_escalation::lock_admin_role_tx(tx).await?;
                    let _ = crate::iam::anti_escalation::lock_settings_auth_tx(tx).await?;

                    let live_actor = crate::iam::resolve_actor_context_tx(
                        tx,
                        actor_id,
                        actor_perms_cap.as_ref(),
                        false,
                    )
                    .await?;
                    if let Some(ref actor) = live_actor {
                        if !actor.permissions.contains("system.settings") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.settings'".into(),
                            ));
                        }
                        if !actor.permissions.contains("system.users") {
                            return Err(CoreError::Forbidden(
                                "Missing required permission 'system.users'".into(),
                            ));
                        }
                        if !actor.is_effective_admin {
                            return Err(CoreError::Forbidden(
                                "Only Admins can modify authentication provider settings".into(),
                            ));
                        }
                    }

                    // Prevent total Admin lockout whenever auth provider settings change (whether
                    // local auth is disabled or all active Admins rely on passwordless SSO).
                    if actor_id.is_some()
                        && let Some(ref ar) = admin_role
                    {
                        let admin_ids: Vec<String> = user_roles::Entity::find()
                            .filter(user_roles::Column::RoleId.eq(ar.id))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|ur| ur.user_id)
                            .collect();
                        let active_admins = if admin_ids.is_empty() {
                            Vec::new()
                        } else {
                            users::Entity::find()
                                .filter(users::Column::Id.is_in(admin_ids))
                                .filter(users::Column::Disabled.eq(false))
                                .all(tx)
                                .await?
                        };

                        if !active_admins.is_empty() {
                            let next_policy =
                                crate::auth::AuthLoginPolicySnapshot::from_auth_settings(
                                    &next_settings,
                                );

                            let oidc_group_maps_admin =
                                !next_settings.oidc.group_claim.trim().is_empty()
                                    && next_settings
                                        .oidc
                                        .group_role_map
                                        .values()
                                        .any(|r| r == ROLE_ADMIN);
                            let fa_group_maps_admin = !next_settings
                                .forward_auth
                                .effective_headers()
                                .2
                                .trim()
                                .is_empty()
                                && next_settings
                                    .forward_auth
                                    .group_role_map
                                    .values()
                                    .any(|r| r == ROLE_ADMIN);

                            let auto_provisions_admin = (next_policy.oidc_issuer.is_some()
                                && next_settings.oidc.auto_provision
                                && (next_settings.oidc.default_role == ROLE_ADMIN
                                    || oidc_group_maps_admin))
                                || (next_policy.plex_usable
                                    && next_settings.plex.auto_provision
                                    && next_settings.plex.default_role == ROLE_ADMIN)
                                || (next_policy.jellyfin_issuer.is_some()
                                    && next_settings.jellyfin.auto_provision
                                    && next_settings.jellyfin.default_role == ROLE_ADMIN)
                                || (next_policy.forward_auth_enabled
                                    && next_settings.forward_auth.auto_provision
                                    && (next_settings.forward_auth.default_role == ROLE_ADMIN
                                        || fa_group_maps_admin));

                            let mut has_usable_admin = auto_provisions_admin;
                            if !has_usable_admin {
                                for admin_user in &active_admins {
                                    if crate::auth::user_has_usable_login_tx(
                                        tx,
                                        admin_user,
                                        &next_policy,
                                        None,
                                    )
                                    .await?
                                    {
                                        has_usable_admin = true;
                                        break;
                                    }
                                }
                            }

                            if !has_usable_admin {
                                let field = if !next_settings.local_auth_enabled {
                                    "local_auth_enabled"
                                } else {
                                    "auth"
                                };
                                return Err(CoreError::validation(
                                    "This authentication configuration would leave zero active Admin accounts with a usable login method",
                                    Some(field),
                                ));
                            }
                        }
                    }

                    let found_roles: std::collections::HashMap<String, roles::Model> =
                        roles::Entity::find()
                            .filter(roles::Column::Name.is_in(unique_role_names))
                            .all(tx)
                            .await?
                            .into_iter()
                            .map(|r| (r.name.clone(), r))
                            .collect();

                    for (field, role_name) in &owned_role_checks {
                        let Some(role_row) = found_roles.get(role_name) else {
                            return Err(CoreError::validation(
                                format!("Role '{role_name}' does not exist"),
                                Some(field),
                            ));
                        };
                        if let Some(ref actor) = live_actor {
                            if role_row.is_system && !actor.is_effective_admin {
                                return Err(CoreError::Forbidden(format!(
                                    "Only Admins can configure '{field}' to assign system role '{role_name}'"
                                )));
                            }
                            let role_perms = crate::iam::load_roles_effective_permissions_conn(
                                tx,
                                &[role_row.id],
                            )
                            .await?;
                            crate::iam::ensure_perms_subset(
                                &actor.permissions,
                                &role_perms,
                                &format!(
                                    "Cannot configure '{field}' with role '{role_name}' holding permissions you do not hold"
                                ),
                            )?;
                        }
                    }

                    let prev_auth: AuthSettings = config_store
                        .get_json_tx(tx, CONFIG_KEY_AUTH)
                        .await?
                        .unwrap_or_default();
                    let mut secrets: AuthSecrets = config_store
                        .get_secret_json_tx(tx, CONFIG_KEY_AUTH_SECRETS)
                        .await?
                        .unwrap_or_default();
                    let has_stored_secret = secrets
                        .oidc_client_secret
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    let prev_issuer = {
                        let t = prev_auth.oidc.issuer_url.trim();
                        (!t.is_empty()).then_some(t)
                    };
                    let next_issuer = {
                        let t = next_settings.oidc.issuer_url.trim();
                        (!t.is_empty()).then_some(t)
                    };
                    let mut secret_changed = false;
                    if incoming_secret.is_none() && has_stored_secret {
                        match (prev_issuer, next_issuer) {
                            (Some(prev), Some(next)) if same_url_origin(prev, next) => {}
                            (None, None) => {}
                            (Some(_), None) => {
                                secrets.oidc_client_secret = None;
                                secret_changed = true;
                            }
                            (None, Some(_)) | (Some(_), Some(_)) => {
                                return Err(CoreError::validation(
                                    "Changing oidc.issuer_url origin requires providing a new oidc_client_secret or clearing it explicitly",
                                    Some("oidc_client_secret"),
                                ));
                            }
                        }
                    }
                    if let Some(raw) = incoming_secret {
                        let trimmed = raw.trim().to_string();
                        secrets.oidc_client_secret = (!trimmed.is_empty()).then_some(trimmed);
                        secret_changed = true;
                    }

                    let prev_fa = &prev_auth.forward_auth;
                    let next_fa = &next_settings.forward_auth;
                    let forward_auth_revoked = (prev_fa.enabled && !next_fa.enabled)
                        || (prev_fa.enabled
                            && (prev_fa.effective_headers() != next_fa.effective_headers()
                                || prev_fa.group_role_map != next_fa.group_role_map
                                || prev_fa.default_role != next_fa.default_role));
                    if forward_auth_revoked {
                        marquee_db::entities::sessions::Entity::delete_many()
                            .filter(
                                marquee_db::entities::sessions::Column::AuthProvider
                                    .eq("forward_auth"),
                            )
                            .exec(tx)
                            .await?;
                    }

                    config_store
                        .upsert_json_tx(tx, CONFIG_KEY_AUTH, &next_settings, SCHEMA_VERSION)
                        .await?;
                    if secret_changed {
                        config_store
                            .upsert_secret_json_tx(
                                tx,
                                CONFIG_KEY_AUTH_SECRETS,
                                &secrets,
                                SCHEMA_VERSION,
                            )
                            .await?;
                    }
                    let has_secret = secrets
                        .oidc_client_secret
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    Ok::<(bool, bool, bool), CoreError>((
                        has_secret,
                        secret_changed,
                        forward_auth_revoked,
                    ))
                })
            })
            .await?;

        self.config.invalidate_key(CONFIG_KEY_AUTH).await;
        if secret_changed {
            self.config.invalidate_key(CONFIG_KEY_AUTH_SECRETS).await;
        }

        Ok((
            AuthSettingsView {
                settings: next_settings,
                has_oidc_client_secret,
            },
            forward_auth_revoked,
        ))
    }

    pub async fn get_automation(&self) -> Result<AutomationSettings, CoreError> {
        Ok(self
            .config
            .get_json::<AutomationSettings>(CONFIG_KEY_AUTOMATION)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn update_automation(
        &self,
        mut input: AutomationSettings,
    ) -> Result<AutomationSettings, CoreError> {
        validate_and_normalize_automation(&mut input)?;
        self.config
            .set_json(CONFIG_KEY_AUTOMATION, &input, SCHEMA_VERSION)
            .await?;
        self.sync_automation_schedules(&input).await?;
        Ok(input)
    }

    pub(crate) async fn sync_automation_schedules(
        &self,
        settings: &AutomationSettings,
    ) -> Result<(), CoreError> {
        let updates: [(&str, i32); 3] = [
            (
                "rss_sync",
                settings.rss_sync_interval_minutes.saturating_mul(60).max(60),
            ),
            (
                "missing_upgrade_sweep",
                settings
                    .missing_upgrade_sweep_interval_minutes
                    .saturating_mul(60)
                    .max(60),
            ),
            (
                "completed_download_handling",
                settings.cdh_interval_seconds.max(15),
            ),
        ];
        let now = Utc::now();
        self.config
            .db()
            .write_tx(|tx| {
                Box::pin(async move {
                    for (task_key, interval_secs) in updates {
                        if let Some(sched) =
                            job_schedules::Entity::find_by_id(task_key).one(tx).await?
                        {
                            let max_next =
                                (now + Duration::seconds(i64::from(interval_secs))).fixed_offset();
                            let mut am: job_schedules::ActiveModel = sched.clone().into();
                            am.interval_secs = Set(interval_secs);
                            if sched.next_run_at > max_next {
                                am.next_run_at = Set(max_next);
                            }
                            am.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    pub async fn get_automation_secrets(&self) -> Result<AutomationSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<AutomationSecrets>(CONFIG_KEY_AUTOMATION_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_automation_view(&self) -> Result<AutomationSettingsView, CoreError> {
        let settings = self.get_automation().await?;
        let secrets = self.get_automation_secrets().await?;
        Ok(AutomationSettingsView {
            settings,
            has_cross_seed_api_key: secrets
                .cross_seed_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
    }

    pub async fn update_automation_with_secrets(
        &self,
        mut input: UpdateAutomationSettingsInput,
    ) -> Result<AutomationSettingsView, CoreError> {
        validate_and_normalize_automation(&mut input.settings)?;
        let prev = self.get_automation().await?;
        let mut secrets = self.get_automation_secrets().await?;
        let has_stored_key = secrets
            .cross_seed_api_key
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let prev_url = prev
            .cross_seed_webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let next_url = input
            .settings
            .cross_seed_webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut secret_changed = false;
        if input.cross_seed_api_key.is_none() && has_stored_key {
            match (prev_url, next_url) {
                (Some(prev_u), Some(next_u)) if same_url_origin(prev_u, next_u) => {}
                (None, None) => {}
                (Some(_), None) => {
                    // Clearing cross_seed_webhook_url while omitting the API key automatically
                    // clears the stored key so a subsequent update to a new URL cannot inherit it.
                    secrets.cross_seed_api_key = None;
                    secret_changed = true;
                }
                (None, Some(_)) | (Some(_), Some(_)) => {
                    return Err(CoreError::validation(
                        "Changing cross_seed_webhook_url origin requires providing a new cross_seed_api_key or clearing it explicitly",
                        Some("cross_seed_api_key"),
                    ));
                }
            }
        }
        if let Some(raw) = input.cross_seed_api_key {
            let trimmed = raw.trim().to_string();
            secrets.cross_seed_api_key = (!trimmed.is_empty()).then_some(trimmed);
            secret_changed = true;
        }
        if secret_changed {
            self.config
                .set_json_and_secret_json(
                    CONFIG_KEY_AUTOMATION,
                    &input.settings,
                    CONFIG_KEY_AUTOMATION_SECRETS,
                    &secrets,
                    SCHEMA_VERSION,
                )
                .await?;
        } else {
            self.config
                .set_json(CONFIG_KEY_AUTOMATION, &input.settings, SCHEMA_VERSION)
                .await?;
        }
        self.sync_automation_schedules(&input.settings).await?;
        Ok(AutomationSettingsView {
            settings: input.settings,
            has_cross_seed_api_key: secrets
                .cross_seed_api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
    }
}

fn validate_forward_auth_header_name(name: &str, field: &'static str) -> Result<(), CoreError> {
    if name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation(
            format!("{field} must be a valid HTTP header name (ASCII letters, digits, '-', '_')"),
            Some(field),
        ));
    }
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "host"
            | "cookie"
            | "authorization"
            | "user-agent"
            | "accept"
            | "accept-language"
            | "accept-encoding"
            | "content-type"
            | "content-length"
            | "origin"
            | "referer"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-real-ip"
            | "cf-connecting-ip"
            | "x-api-key"
            | "x-requested-with"
    ) {
        return Err(CoreError::validation(
            format!("{field} cannot use standard or proxy-transport header '{name}'"),
            Some(field),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_automation_rejects_nan_negatives_and_invalid_protocol() {
        let mut ok = AutomationSettings::default();
        assert!(validate_and_normalize_automation(&mut ok).is_ok());

        let mut bad_nan = AutomationSettings {
            default_seed_ratio_limit: Some(f64::NAN),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_nan).is_err());

        let mut bad_stalled = AutomationSettings {
            max_stalled_mins: 0,
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_stalled).is_err());

        let mut bad_proto = AutomationSettings {
            protocol_preference: "ftp".to_string(),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_proto).is_err());

        let mut alias_proto = AutomationSettings {
            protocol_preference: "USENET".to_string(),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut alias_proto).is_ok());
        assert_eq!(alias_proto.protocol_preference, "prefer_usenet");

        let mut bad_webhook = AutomationSettings {
            cross_seed_webhook_url: Some("https://user:pass@cross-seed.local/api/webhook".into()),
            ..Default::default()
        };
        assert!(validate_and_normalize_automation(&mut bad_webhook).is_err());
    }

    #[test]
    fn validate_clean_url_rejects_embedded_credentials() {
        assert!(validate_clean_url("https://user:secret@example.com", "public_url").is_err());
        assert_eq!(
            validate_clean_url("https://example.com/marquee/", "public_url").unwrap(),
            "https://example.com/marquee"
        );
    }

    #[tokio::test]
    async fn update_automation_syncs_job_schedule_intervals() {
        use std::sync::Arc;
        use tempfile::TempDir;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("settings_sched.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let svc = SettingsService::new(cfg, HttpClientFactory::new_default())
            .with_http_resilience(HttpResilience::new());

        let auto = AutomationSettings {
            rss_sync_interval_minutes: 20,
            missing_upgrade_sweep_interval_minutes: 90,
            cdh_interval_seconds: 45,
            ..Default::default()
        };
        svc.update_automation(auto).await.unwrap();

        let rss = job_schedules::Entity::find_by_id("rss_sync")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        let sweep = job_schedules::Entity::find_by_id("missing_upgrade_sweep")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        let cdh = job_schedules::Entity::find_by_id("completed_download_handling")
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rss.interval_secs, 1200);
        assert_eq!(sweep.interval_secs, 5400);
        assert_eq!(cdh.interval_secs, 45);
    }
}
