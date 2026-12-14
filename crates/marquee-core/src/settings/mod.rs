mod metadata;
mod types;

use std::collections::{BTreeMap, HashSet};

use async_trait::async_trait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};
use url::Url;

use marquee_db::entities::roles;
use marquee_integrations::http::{
    HttpClientFactory, redact_urls_in_text, same_url_origin, validate_base_url,
};

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK;
use crate::outbox::OutboxHandler;

pub use self::metadata::AnimeMappingSyncJobHandler;
pub use self::types::{
    AuthSecrets, AuthSettings, AuthSettingsView, AutomationSecrets, AutomationSettings,
    AutomationSettingsView, ForwardAuthConfig, GeneralSettings, JellyfinAuthConfig,
    MetadataSecrets, MetadataSettings, MetadataSettingsView, OidcPublicConfig, PlexAuthConfig,
    TvMazeTestOutcome, UpdateAuthSettingsInput, UpdateAutomationSettingsInput,
    UpdateMetadataSettingsInput,
};

pub const CONFIG_KEY_GENERAL: &str = "settings.general";
pub const CONFIG_KEY_AUTH: &str = "settings.auth";
pub const CONFIG_KEY_AUTH_SECRETS: &str = "settings.auth.secrets";
pub const CONFIG_KEY_AUTOMATION: &str = "settings.automation";
pub const CONFIG_KEY_AUTOMATION_SECRETS: &str = "settings.automation.secrets";
pub const CONFIG_KEY_METADATA: &str = "settings.metadata";
pub const CONFIG_KEY_METADATA_SECRETS: &str = "settings.metadata.secrets";

pub const JOB_ANIME_MAPPING_SYNC: &str = "anime_mapping_sync";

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
    if input.max_concurrent_downloads < 1 || input.max_concurrent_downloads > 100 {
        return Err(CoreError::validation(
            "max_concurrent_downloads must be between 1 and 100",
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
}

impl SettingsService {
    pub fn new(config: ConfigStore, http: HttpClientFactory) -> Self {
        Self { config, http }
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
        self.config
            .set_json(CONFIG_KEY_GENERAL, &input, SCHEMA_VERSION)
            .await?;
        Ok(input)
    }

    pub async fn get_auth_secrets(&self) -> Result<AuthSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<AuthSecrets>(CONFIG_KEY_AUTH_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    pub async fn get_auth(&self) -> Result<AuthSettingsView, CoreError> {
        let settings = self
            .config
            .get_json::<AuthSettings>(CONFIG_KEY_AUTH)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default();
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
        mut input: UpdateAuthSettingsInput,
    ) -> Result<AuthSettingsView, CoreError> {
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
        let unique_role_names: Vec<String> = role_checks
            .iter()
            .map(|(_, name)| (*name).to_string())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let found_roles: HashSet<String> = roles::Entity::find()
            .filter(roles::Column::Name.is_in(unique_role_names))
            .all(self.config.db().read().conn())
            .await?
            .into_iter()
            .map(|r| r.name)
            .collect();
        for (field, role_name) in role_checks {
            if !found_roles.contains(role_name) {
                return Err(CoreError::validation(
                    format!("Role '{role_name}' does not exist"),
                    Some(field),
                ));
            }
        }

        let prev_auth = self.get_auth().await?;
        let mut secrets = self.get_auth_secrets().await?;
        let has_stored_secret = secrets
            .oidc_client_secret
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let prev_issuer = {
            let t = prev_auth.settings.oidc.issuer_url.trim();
            (!t.is_empty()).then_some(t)
        };
        let next_issuer = {
            let t = input.settings.oidc.issuer_url.trim();
            (!t.is_empty()).then_some(t)
        };
        let mut secret_changed = false;
        if input.oidc_client_secret.is_none() && has_stored_secret {
            match (prev_issuer, next_issuer) {
                (Some(prev), Some(next)) if same_url_origin(prev, next) => {}
                (None, None) => {}
                (Some(_), None) => {
                    // Clearing issuer_url while omitting the secret automatically clears the stored
                    // secret so a subsequent update setting a new origin can never inherit it.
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
        if let Some(raw) = input.oidc_client_secret {
            let trimmed = raw.trim().to_string();
            secrets.oidc_client_secret = (!trimmed.is_empty()).then_some(trimmed);
            secret_changed = true;
        }
        if secret_changed {
            self.config
                .set_json_and_secret_json(
                    CONFIG_KEY_AUTH,
                    &input.settings,
                    CONFIG_KEY_AUTH_SECRETS,
                    &secrets,
                    SCHEMA_VERSION,
                )
                .await?;
        } else {
            self.config
                .set_json(CONFIG_KEY_AUTH, &input.settings, SCHEMA_VERSION)
                .await?;
        }

        Ok(AuthSettingsView {
            settings: input.settings,
            has_oidc_client_secret: secrets
                .oidc_client_secret
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        })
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
        Ok(input)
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

/// Outbox consumer for `OUTBOX_TOPIC_CROSS_SEED_WEBHOOK`.
///
/// Reads the configured `cross_seed_webhook_url` and encrypted `cross_seed_api_key`
/// from `SettingsService`, validates SSRF rules, and POSTs `{ "path": ... }` to Cross-Seed.
pub struct CrossSeedOutboxHandler {
    settings: SettingsService,
    http: HttpClientFactory,
}

impl CrossSeedOutboxHandler {
    pub fn new(settings: SettingsService, http: HttpClientFactory) -> Self {
        Self { settings, http }
    }
}

#[async_trait]
impl OutboxHandler for CrossSeedOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        if topic != OUTBOX_TOPIC_CROSS_SEED_WEBHOOK {
            return Ok(());
        }
        let automation = self.settings.get_automation().await?;
        let Some(webhook_url) = automation
            .cross_seed_webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let validated_url = validate_base_url(webhook_url, "")
            .map_err(|e| anyhow::anyhow!("Cross-Seed webhook URL blocked by SSRF policy: {e}"))?;
        let secrets = self.settings.get_automation_secrets().await?;
        let path = payload
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let info_hash = payload
            .get("info_hash")
            .and_then(Value::as_str)
            .unwrap_or_default();

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| anyhow::anyhow!("Failed building Cross-Seed HTTP client: {e}"))?;
        let mut req = client
            .post(&validated_url)
            .timeout(std::time::Duration::from_secs(10))
            .json(&json!({
                "infoHash": info_hash,
                "path": path,
            }));
        if let Some(key) = secrets
            .cross_seed_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.header("X-Api-Key", key);
        }

        let res = req.send().await.map_err(|e| {
            anyhow::anyhow!(
                "Cross-Seed webhook request failed: {}",
                redact_urls_in_text(&e.to_string())
            )
        })?;
        if !res.status().is_success() {
            anyhow::bail!("Cross-Seed webhook returned HTTP {}", res.status());
        }
        tracing::info!(path, "dispatched Cross-Seed webhook");
        Ok(())
    }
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
}
