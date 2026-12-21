mod metadata;
mod types;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseBackend, EntityTrait, QueryFilter,
    QuerySelect, Set,
};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

use marquee_db::entities::{
    job_schedules, roles, user_calendar_tokens, user_roles, users,
};
use marquee_domain::{UserId, permissions::ROLE_ADMIN};
use marquee_integrations::http::{
    HttpClientFactory, is_ssrf_blocked_error, redact_urls_in_text, same_url_origin,
    validate_base_url,
};
use marquee_integrations::resilience::{
    HttpResilience, is_permanent_http_status, parse_rate_limit_retry_after,
};

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK;
use crate::outbox::{OutboxDispatchError, OutboxHandler};

pub use self::metadata::{AnimeMappingSyncJobHandler, ImdbRatingsSyncJobHandler};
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
pub const CONFIG_KEY_CALENDAR_FEED_TOKEN: &str = "auth.calendar_feed_token";
pub const CONFIG_KEY_AUTOMATION: &str = "settings.automation";
pub const CONFIG_KEY_AUTOMATION_SECRETS: &str = "settings.automation.secrets";
pub const CONFIG_KEY_METADATA: &str = "settings.metadata";
pub const CONFIG_KEY_METADATA_SECRETS: &str = "settings.metadata.secrets";

pub const JOB_ANIME_MAPPING_SYNC: &str = "anime_mapping_sync";
pub const JOB_IMDB_RATINGS_SYNC: &str = "imdb_ratings_sync";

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
    calendar_token_lock: Arc<Mutex<()>>,
}

impl SettingsService {
    pub fn new(config: ConfigStore, http: HttpClientFactory) -> Self {
        Self {
            config,
            http,
            http_resilience: HttpResilience::new(),
            calendar_token_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_http_resilience(mut self, resilience: HttpResilience) -> Self {
        self.http_resilience = resilience;
        self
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
        mut input: UpdateAuthSettingsInput,
        actor_id: Option<UserId>,
        actor_permissions: Option<&std::collections::BTreeSet<String>>,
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
        // verification, OIDC secret-origin verification, and settings writes atomically in `write_tx`.
        let (has_oidc_client_secret, secret_changed) = self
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
                    // Serialize concurrent Admin lockout mutations with `ensure_not_last_admin`
                    // by taking an exclusive row lock on `roles(Admin)` on PostgreSQL first.
                    let mut admin_role_query =
                        roles::Entity::find().filter(roles::Column::Name.eq(ROLE_ADMIN));
                    if tx.get_database_backend() == DatabaseBackend::Postgres {
                        admin_role_query = admin_role_query.lock_exclusive();
                    }
                    let admin_role = admin_role_query.one(tx).await?;

                    let live_actor = crate::iam::resolve_actor_context_tx(
                        tx,
                        actor_id,
                        actor_perms_cap.as_ref(),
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
                    }

                    // Prevent total Admin lockout when an interactive admin disables local password login (MED-5).
                    if !next_settings.local_auth_enabled && actor_id.is_some() {
                        let next_policy =
                            crate::auth::AuthLoginPolicySnapshot::from_auth_settings(&next_settings);

                        let auto_provisions_admin = (next_policy.oidc_issuer.is_some()
                            && next_settings.oidc.auto_provision
                            && (next_settings.oidc.default_role == ROLE_ADMIN
                                || next_settings
                                    .oidc
                                    .group_role_map
                                    .values()
                                    .any(|r| r == ROLE_ADMIN)))
                            || (next_policy.plex_usable
                                && next_settings.plex.auto_provision
                                && next_settings.plex.default_role == ROLE_ADMIN)
                            || (next_policy.jellyfin_issuer.is_some()
                                && next_settings.jellyfin.auto_provision
                                && next_settings.jellyfin.default_role == ROLE_ADMIN)
                            || (next_policy.forward_auth_enabled
                                && next_settings.forward_auth.auto_provision
                                && (next_settings.forward_auth.default_role == ROLE_ADMIN
                                    || next_settings
                                        .forward_auth
                                        .group_role_map
                                        .values()
                                        .any(|r| r == ROLE_ADMIN)));

                        let mut has_usable_external_admin = auto_provisions_admin;
                        if !has_usable_external_admin
                            && let Some(ref ar) = admin_role
                        {
                            let admin_ids: Vec<String> = user_roles::Entity::find()
                                .filter(user_roles::Column::RoleId.eq(ar.id))
                                .all(tx)
                                .await?
                                .into_iter()
                                .map(|ur| ur.user_id)
                                .collect();
                            if !admin_ids.is_empty() {
                                let active_admins = users::Entity::find()
                                    .filter(users::Column::Id.is_in(admin_ids))
                                    .filter(users::Column::Disabled.eq(false))
                                    .all(tx)
                                    .await?;
                                for admin_user in &active_admins {
                                    if crate::auth::user_has_usable_login_tx(
                                        tx,
                                        admin_user,
                                        &next_policy,
                                        None,
                                    )
                                    .await?
                                    {
                                        has_usable_external_admin = true;
                                        break;
                                    }
                                }
                            }
                        }

                        if !has_usable_external_admin {
                            return Err(CoreError::validation(
                                "Cannot disable local authentication until at least one active Admin account has a linked external login identity matching an enabled, configured provider",
                                Some("local_auth_enabled"),
                            ));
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
                            let role_perms = crate::iam::users::load_roles_effective_permissions_conn(
                                tx,
                                &[role_row.id],
                            )
                            .await?;
                            crate::iam::users::ensure_perms_subset(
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
                    Ok::<(bool, bool), CoreError>((has_secret, secret_changed))
                })
            })
            .await?;

        self.config.invalidate_key(CONFIG_KEY_AUTH).await;
        if secret_changed {
            self.config.invalidate_key(CONFIG_KEY_AUTH_SECRETS).await;
        }

        Ok(AuthSettingsView {
            settings: next_settings,
            has_oidc_client_secret,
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

    /// Reads the encrypted dedicated calendar iCal feed token without writing to the database.
    pub async fn get_calendar_feed_token(&self) -> Result<Option<String>, CoreError> {
        let token = self
            .config
            .get_secret(CONFIG_KEY_CALENDAR_FEED_TOKEN)
            .await?
            .map(|s| s.expose_secret().trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(token)
    }

    /// Returns the encrypted dedicated calendar iCal feed token, generating and persisting one
    /// on first fetch under an instance-owned lock so concurrent callers agree on the same token.
    pub async fn get_or_create_calendar_feed_token(&self) -> Result<String, CoreError> {
        if let Some(existing) = self.get_calendar_feed_token().await? {
            return Ok(existing);
        }
        let _guard = self.calendar_token_lock.lock().await;
        if let Some(existing) = self.get_calendar_feed_token().await? {
            return Ok(existing);
        }
        let token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        self.config
            .set_secret(
                CONFIG_KEY_CALENDAR_FEED_TOKEN,
                &SecretString::from(token.clone()),
                SCHEMA_VERSION,
            )
            .await?;
        Ok(token)
    }

    /// Generates and persists a fresh encrypted calendar iCal feed token, immediately invalidating
    /// any previously issued token.
    pub async fn rotate_calendar_feed_token(&self) -> Result<String, CoreError> {
        let _guard = self.calendar_token_lock.lock().await;
        let token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        self.config
            .set_secret(
                CONFIG_KEY_CALENDAR_FEED_TOKEN,
                &SecretString::from(token.clone()),
                SCHEMA_VERSION,
            )
            .await?;
        Ok(token)
    }

    fn user_calendar_token_aad(user_id: UserId) -> Vec<u8> {
        format!("user_calendar_tokens:{user_id}").into_bytes()
    }

    /// Reads the authenticated user's personal calendar iCal feed token without writing (`ReadDb`).
    pub async fn get_user_calendar_feed_token(
        &self,
        user_id: UserId,
    ) -> Result<Option<String>, CoreError> {
        let conn = self.config.db().read().conn();
        let Some(row) = user_calendar_tokens::Entity::find_by_id(user_id.to_string())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let aad = Self::user_calendar_token_aad(user_id);
        let plain = self
            .config
            .secret_key()
            .decrypt_with_aad(&row.token_enc, &aad)
            .map_err(CoreError::from)?;
        let trimmed = plain.expose_secret().trim().to_string();
        Ok((!trimmed.is_empty()).then_some(trimmed))
    }

    /// Mints or rotates the authenticated user's personal revocable calendar iCal feed token (`F-09`).
    pub async fn rotate_user_calendar_feed_token(
        &self,
        user_id: UserId,
    ) -> Result<String, CoreError> {
        let raw_token = format!("mqc_{}", crate::crypto::generate_opaque_token());
        let token_hash = crate::crypto::sha256_hex(&raw_token);
        let aad = Self::user_calendar_token_aad(user_id);
        let token_enc = self
            .config
            .secret_key()
            .encrypt_with_aad(&raw_token, &aad)
            .map_err(CoreError::Internal)?;
        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();

        self.config
            .db()
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let token_hash = token_hash.clone();
                let token_enc = token_enc.clone();
                Box::pin(async move {
                    let Some(user) = users::Entity::find_by_id(&uid_str).one(tx).await? else {
                        return Err(CoreError::NotFound("User not found".to_string()));
                    };
                    if user.disabled {
                        return Err(CoreError::Forbidden("Account is disabled".to_string()));
                    }
                    let model = user_calendar_tokens::ActiveModel {
                        user_id: Set(uid_str),
                        token_hash: Set(token_hash),
                        token_enc: Set(token_enc),
                        created_at: Set(now),
                        updated_at: Set(now),
                    };
                    user_calendar_tokens::Entity::insert(model)
                        .on_conflict(
                            sea_orm::sea_query::OnConflict::column(
                                user_calendar_tokens::Column::UserId,
                            )
                            .update_columns([
                                user_calendar_tokens::Column::TokenHash,
                                user_calendar_tokens::Column::TokenEnc,
                                user_calendar_tokens::Column::UpdatedAt,
                            ])
                            .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        Ok(raw_token)
    }

    /// Verifies a per-user calendar iCal feed token on `ReadDb`, rejecting tokens belonging to
    /// disabled users or users who no longer hold `calendar.view` (`F-09`).
    pub async fn verify_user_calendar_feed_token(
        &self,
        candidate: &str,
    ) -> Result<Option<UserId>, CoreError> {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let token_hash = crate::crypto::sha256_hex(trimmed);
        let conn = self.config.db().read().conn();
        let Some(row) = user_calendar_tokens::Entity::find()
            .filter(user_calendar_tokens::Column::TokenHash.eq(&token_hash))
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let Some(user) = users::Entity::find_by_id(&row.user_id).one(conn).await? else {
            return Ok(None);
        };
        if user.disabled {
            return Ok(None);
        }
        let principal = crate::auth::load_principal_conn(conn, &user).await?;
        if !principal.has_permission("calendar.view") {
            return Ok(None);
        }
        Ok(Some(principal.user_id))
    }

    /// Strictly read-only constant-time verification of a candidate calendar iCal feed token.
    pub async fn verify_calendar_feed_token(&self, candidate: &str) -> Result<bool, CoreError> {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let Some(stored) = self.get_calendar_feed_token().await? else {
            return Ok(false);
        };
        Ok(constant_time_eq_secret(&stored, trimmed))
    }
}

fn constant_time_eq_secret(a: &str, b: &str) -> bool {
    let ha = Sha256::digest(a.as_bytes());
    let hb = Sha256::digest(b.as_bytes());
    let mut diff: u8 = 0;
    for (x, y) in ha.iter().zip(hb.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0 && a.len() == b.len()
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

fn build_cross_seed_payload(payload: &Value) -> Value {
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut body = serde_json::Map::new();
    body.insert("path".to_string(), json!(path));
    if let Some(info_hash) = payload
        .get("info_hash")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        body.insert("infoHash".to_string(), json!(info_hash));
    }
    Value::Object(body)
}

#[async_trait]
impl OutboxHandler for CrossSeedOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        let cancel = CancellationToken::new();
        self.dispatch_with_cancel(topic, payload, &cancel).await
    }

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if topic != OUTBOX_TOPIC_CROSS_SEED_WEBHOOK {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Cross-Seed dispatch cancelled", None).into());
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
        let validated_url = validate_base_url(webhook_url, "").map_err(|e| {
            anyhow::Error::new(OutboxDispatchError::permanent(format!(
                "Cross-Seed webhook URL blocked by SSRF policy: {e}"
            )))
        })?;
        let secrets = self.settings.get_automation_secrets().await?;
        let path = payload
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let body = build_cross_seed_payload(payload);

        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| anyhow::anyhow!("Failed building Cross-Seed HTTP client: {e}"))?;
        let mut req = client
            .post(&validated_url)
            .timeout(std::time::Duration::from_secs(10))
            .json(&body);
        if let Some(key) = secrets
            .cross_seed_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req = req.header("X-Api-Key", key);
        }

        let send_res = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(OutboxDispatchError::transient("Cross-Seed dispatch cancelled", None).into());
            }
            r = req.send() => r,
        };
        let res = send_res.map_err(|e| {
            let clean = e.without_url();
            let msg = format!(
                "Cross-Seed webhook request failed: {}",
                redact_urls_in_text(&clean.to_string())
            );
            if is_ssrf_blocked_error(&clean) {
                anyhow::Error::new(OutboxDispatchError::permanent(msg))
            } else {
                anyhow::Error::new(OutboxDispatchError::transient(msg, None))
            }
        })?;
        if !res.status().is_success() {
            let status = res.status();
            let msg = format!("Cross-Seed webhook returned HTTP {status}");
            if is_permanent_http_status(status) {
                return Err(OutboxDispatchError::permanent(msg).into());
            }
            let retry_after = parse_rate_limit_retry_after(res.headers());
            return Err(OutboxDispatchError::transient(msg, retry_after).into());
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

    #[test]
    fn cross_seed_payload_omits_empty_info_hash() {
        let without_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "",
        }));
        assert_eq!(
            without_hash,
            json!({ "path": "/media/Movies/Dune (2024)/Dune.mkv" })
        );
        assert!(without_hash.get("infoHash").is_none());

        let with_whitespace_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "   ",
        }));
        assert!(with_whitespace_hash.get("infoHash").is_none());

        let with_hash = build_cross_seed_payload(&json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv",
            "info_hash": "abcdef123456",
        }));
        assert_eq!(
            with_hash,
            json!({
                "path": "/media/Movies/Dune (2024)/Dune.mkv",
                "infoHash": "abcdef123456",
            })
        );
    }

    #[tokio::test]
    async fn update_automation_syncs_job_schedule_intervals() {
        use std::sync::Arc;
        use marquee_db::DbPools;
        use tempfile::TempDir;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("settings_sched.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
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

    #[tokio::test]
    async fn calendar_feed_token_is_encrypted_idempotent_verifiable_and_rotatable() {
        use marquee_db::{DbPools, entities::settings as settings_entity};
        use tempfile::TempDir;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("calendar_token.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = DbPools::connect_and_migrate(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let svc = SettingsService::new(cfg, HttpClientFactory::new_default());

        assert!(svc.get_calendar_feed_token().await.unwrap().is_none());
        assert!(!svc.verify_calendar_feed_token("anything").await.unwrap());

        let tok1 = svc.get_or_create_calendar_feed_token().await.unwrap();
        assert!(tok1.starts_with("mqc_"));
        assert_eq!(svc.get_or_create_calendar_feed_token().await.unwrap(), tok1);

        // Verify stored encrypted in settings table (never plaintext)
        let row = settings_entity::Entity::find_by_id(CONFIG_KEY_CALENDAR_FEED_TOKEN)
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(row.encrypted);
        assert_ne!(row.value_text, tok1);

        assert!(svc.verify_calendar_feed_token(&tok1).await.unwrap());
        assert!(!svc.verify_calendar_feed_token("mqc_wrong").await.unwrap());

        let tok2 = svc.rotate_calendar_feed_token().await.unwrap();
        assert_ne!(tok1, tok2);
        assert!(!svc.verify_calendar_feed_token(&tok1).await.unwrap());
        assert!(svc.verify_calendar_feed_token(&tok2).await.unwrap());
    }
}
