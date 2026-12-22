//! Declarative settings backup/restore registry and atomic database secret-key rotation.
//!
//! Owns [`SETTING_DESCRIPTORS`] (single source of truth for allowed settings keys, encryption
//! flags, and backup inclusion policy), validated configuration backups/restores, and
//! [`rotate_database_secret_key`] for offline `marquee rotate-key` re-encryption across all
//! encrypted tables.
//! Does *not* own individual settings domain services (`settings/`, `requests/`, `watchlist/`).

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set, sea_query::OnConflict};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use marquee_db::DbPools;
use marquee_db::entities::{
    download_clients, import_lists, indexers, media_servers, notification_channels,
    pending_delayed_grabs, roles, root_folders, settings, user_calendar_tokens, user_identities,
    user_invites, user_watchlist_links,
};
use marquee_domain::EpisodeOrdering;
use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::BadGroupsFeed;
use marquee_integrations::http::validate_base_url;

use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
use crate::error::CoreError;
use crate::jobs::{JobContext, JobEngine, JobHandler};
use crate::media_fs::{
    CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT,
    ensure_recycle_bin_disjoint_from_root_async, is_read_only_env_locked, is_valid_safe_unix_mode,
    validate_non_root_non_system_path, validate_recycle_bin_path, validate_recycle_bin_path_async,
};
use crate::quality::CONFIG_KEY_QUALITY_GITHUB_TOKEN;
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};
use crate::routing::{CONFIG_KEY_VERSIONS_SETTINGS, VersionsSettings};
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH,
    CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA, CONFIG_KEY_METADATA_SECRETS, GeneralSettings,
    MetadataSecrets, MetadataSettings,
};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, JOB_PLEX_WATCHLIST_SYNC, WatchlistSettings};

use super::{
    SystemService, read_confined_file_bounded, remove_confined_regular_file,
    validate_safe_filename,
};

pub const JOB_CONFIG_BACKUP: &str = "config_backup";
const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
const SUPPORTED_BACKUP_SCHEMA_VERSION: i32 = 1;
const MAX_SETTING_KEY_LEN: usize = 128;
const MAX_BACKUP_SETTINGS: usize = 64;
const MAX_TRUSTED_PROXIES: usize = 64;
const MAX_EXTENSIONS: usize = 100;
const MAX_EXTENSION_LEN: usize = 32;
const MAX_TEMPLATE_LEN: usize = 512;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: u32 = 3650;

const KEY_PROWLARR_CONFIG: &str = "prowlarr.config";
const KEY_PROWLARR_API_KEY: &str = "prowlarr.api_key";
const KEY_BAD_GROUPS_FEED: &str = "quality.bad_groups_feed";
const KEY_PLEX_CLIENT_ID: &str = "auth.plex_client_id";
const KEY_BUILTIN_QUALITY_SEEDED: &str = "quality.builtin_defaults_seeded";
const KEY_ANIME_QUALITY_SEEDED: &str = "quality.anime_defaults_seeded";
const KEY_SIMPLE_STAGE_GROUPS_BACKFILLED: &str = "quality.simple_stage_groups_v2_backfilled";
const KEY_SERIES_ROLLUPS_V2_BACKFILLED: &str = "catalog.series_rollups_v2_backfilled";

/// Declares whether a registered setting key is exported during configuration backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupPolicy {
    /// Included in backup snapshots and validated on restore.
    Include,
    /// Ephemeral/operational key allowed in `settings` but omitted from newly created backups.
    ExcludeEphemeral,
}

/// Declarative descriptor for a persistent `settings` table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDescriptor {
    pub key: &'static str,
    pub encrypted: bool,
    pub backup_policy: BackupPolicy,
    pub triggers_schedule_resync: bool,
}

/// Single source of truth for every allowed `settings` table key, its encryption requirement,
/// and its backup/restore policy.
pub const SETTING_DESCRIPTORS: &[SettingDescriptor] = &[
    SettingDescriptor {
        key: CONFIG_KEY_GENERAL,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTH,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTH_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_CALENDAR_FEED_TOKEN,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTOMATION,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: true,
    },
    SettingDescriptor {
        key: CONFIG_KEY_AUTOMATION_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_METADATA,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: true,
    },
    SettingDescriptor {
        key: CONFIG_KEY_METADATA_SECRETS,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_MEDIA_MANAGEMENT,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_HYGIENE_POLICY,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_VERSIONS_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_REQUESTS_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: CONFIG_KEY_WATCHLIST_SETTINGS,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: true,
    },
    SettingDescriptor {
        key: CONFIG_KEY_QUALITY_GITHUB_TOKEN,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PROWLARR_CONFIG,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PROWLARR_API_KEY,
        encrypted: true,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_BAD_GROUPS_FEED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_PLEX_CLIENT_ID,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_BUILTIN_QUALITY_SEEDED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_ANIME_QUALITY_SEEDED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_SIMPLE_STAGE_GROUPS_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
    SettingDescriptor {
        key: KEY_SERIES_ROLLUPS_V2_BACKFILLED,
        encrypted: false,
        backup_policy: BackupPolicy::Include,
        triggers_schedule_resync: false,
    },
];

/// Returns all registered persistent [`SettingDescriptor`]s.
pub fn setting_descriptors() -> &'static [SettingDescriptor] {
    SETTING_DESCRIPTORS
}

/// Looks up the declarative [`SettingDescriptor`] for a `settings.key`.
pub fn find_setting_descriptor(key: &str) -> Option<&'static SettingDescriptor> {
    SETTING_DESCRIPTORS.iter().find(|d| d.key == key)
}

#[derive(Debug, Clone, Deserialize)]
struct ProwlarrConfigBackup {
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    #[allow(dead_code)]
    sync_indexers: bool,
    #[serde(default)]
    #[allow(dead_code)]
    sync_download_clients: bool,
    #[serde(default)]
    tag_filter: String,
    #[serde(default)]
    #[allow(dead_code)]
    last_synced_at: Option<DateTime<Utc>>,
    #[serde(default)]
    #[allow(dead_code)]
    synced_indexer_ids: Vec<i64>,
    #[serde(default)]
    #[allow(dead_code)]
    synced_download_client_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEntryView {
    pub filename: String,
    pub size_bytes: u64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupSnapshot {
    schema_version: i32,
    created_at: DateTime<Utc>,
    marquee_version: String,
    settings: Vec<BackupSettingRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupSettingRow {
    key: String,
    schema_version: i32,
    value_text: String,
    encrypted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRestoreSummary {
    pub filename: String,
    pub settings_restored: usize,
}

fn is_secret_setting_key(key: &str) -> bool {
    find_setting_descriptor(key).is_some_and(|d| d.encrypted)
}

fn is_allowed_setting_key(key: &str) -> bool {
    find_setting_descriptor(key).is_some()
}

fn validate_backup_clean_url(raw: &str, field: &str) -> Result<(), CoreError> {
    let validated =
        validate_base_url(raw, "").map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    let parsed = Url::parse(&validated)
        .map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            format!("{field} must use http:// or https://"),
            Some(field),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::validation(
            format!("{field} must not contain embedded credentials"),
            Some(field),
        ));
    }
    if parsed.origin().ascii_serialization() == "null" {
        return Err(CoreError::validation(
            format!("{field} must have a valid host"),
            Some(field),
        ));
    }
    Ok(())
}

fn validate_trusted_proxy_entry(raw: &str) -> Result<(), CoreError> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(());
    }
    if let Some((ip_part, prefix_part)) = t.split_once('/') {
        let ip: IpAddr = ip_part.parse().map_err(|_| {
            CoreError::validation(
                format!("Invalid trusted_proxies CIDR '{t}' in backup"),
                Some("content"),
            )
        })?;
        let prefix: u8 = prefix_part.parse().map_err(|_| {
            CoreError::validation(
                format!("Invalid trusted_proxies CIDR prefix '{t}' in backup"),
                Some("content"),
            )
        })?;
        let max_bits = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if prefix == 0 || prefix > max_bits {
            return Err(CoreError::validation(
                format!("Invalid or wildcard trusted_proxies CIDR '{t}' in backup"),
                Some("content"),
            ));
        }
        return Ok(());
    }
    t.parse::<IpAddr>().map_err(|_| {
        CoreError::validation(
            format!("Invalid trusted_proxies IP '{t}' in backup"),
            Some("content"),
        )
    })?;
    Ok(())
}

fn validate_frame_ancestors_backup(raw: &str) -> Result<(), CoreError> {
    let trimmed = raw.trim();
    let value = if trimmed.is_empty() {
        "'self'"
    } else {
        trimmed
    };
    if value.len() > 512 {
        return Err(CoreError::validation(
            "frame_ancestors must be at most 512 characters",
            Some("content"),
        ));
    }
    if value
        .chars()
        .any(|c| !c.is_ascii() || c.is_ascii_control() || matches!(c, ';' | ',' | '"' | '\\'))
    {
        return Err(CoreError::validation(
            "frame_ancestors contains invalid CSP characters",
            Some("content"),
        ));
    }
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if tokens.is_empty() {
        return Err(CoreError::validation(
            "frame_ancestors must not be empty",
            Some("content"),
        ));
    }
    if tokens.len() > 1 && tokens.iter().any(|t| t.eq_ignore_ascii_case("'none'")) {
        return Err(CoreError::validation(
            "frame_ancestors cannot combine 'none' with other sources",
            Some("content"),
        ));
    }
    for token in &tokens {
        let lower = token.to_ascii_lowercase();
        if lower == "*" {
            return Err(CoreError::validation(
                "Wildcard '*' is not permitted in frame_ancestors",
                Some("content"),
            ));
        }
        if lower.starts_with("javascript:")
            || lower.starts_with("data:")
            || lower.starts_with("blob:")
            || lower.starts_with("vbscript:")
            || lower.starts_with("filesystem:")
        {
            return Err(CoreError::validation(
                format!("Unsafe scheme in frame_ancestors: {token}"),
                Some("content"),
            ));
        }
    }
    Ok(())
}

fn validate_forward_auth_header_backup(name: &str, field: &str) -> Result<(), CoreError> {
    if name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(CoreError::validation(
            format!("{field} must be a valid HTTP header name"),
            Some("content"),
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
            Some("content"),
        ));
    }
    Ok(())
}

fn validate_general_settings_backup(g: &GeneralSettings) -> Result<(), CoreError> {
    if g.instance_name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.general.instance_name must not contain control characters",
            Some("content"),
        ));
    }
    let name = g.instance_name.trim();
    if name.is_empty() || name.len() > 128 {
        return Err(CoreError::validation(
            "settings.general.instance_name must be between 1 and 128 characters",
            Some("content"),
        ));
    }
    let public_url = g.public_url.trim().trim_end_matches('/');
    if !public_url.is_empty() {
        validate_backup_clean_url(public_url, "settings.general.public_url")?;
    }
    if g.trusted_proxies.len() > MAX_TRUSTED_PROXIES {
        return Err(CoreError::validation(
            format!("settings.general.trusted_proxies cannot exceed {MAX_TRUSTED_PROXIES} entries"),
            Some("content"),
        ));
    }
    for entry in &g.trusted_proxies {
        validate_trusted_proxy_entry(entry)?;
    }
    validate_frame_ancestors_backup(&g.frame_ancestors)?;
    let tz = g.timezone.trim();
    if tz.len() > 64 || tz.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.general.timezone is invalid",
            Some("content"),
        ));
    }
    let lang = g.language.trim();
    if lang.len() > 32 || lang.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.general.language is invalid",
            Some("content"),
        ));
    }
    if !matches!(
        g.log_level.trim().to_ascii_lowercase().as_str(),
        "" | "trace" | "debug" | "info" | "warn" | "warning" | "error"
    ) {
        return Err(CoreError::validation(
            format!("settings.general.log_level '{}' is invalid", g.log_level),
            Some("content"),
        ));
    }
    Ok(())
}

fn validate_auth_settings_backup(a: &AuthSettings) -> Result<Vec<String>, CoreError> {
    if a.session_lifetime_days < 1 || a.session_lifetime_days > 365 {
        return Err(CoreError::validation(
            "settings.auth.session_lifetime_days must be between 1 and 365",
            Some("content"),
        ));
    }
    if a.oidc.group_role_map.len() > 128 {
        return Err(CoreError::validation(
            "settings.auth.oidc.group_role_map cannot exceed 128 entries",
            Some("content"),
        ));
    }
    let oidc_issuer = a.oidc.issuer_url.trim();
    if !oidc_issuer.is_empty() {
        validate_backup_clean_url(oidc_issuer, "settings.auth.oidc.issuer_url")?;
    }
    if a.plex.allowed_machine_ids.len() > 128 {
        return Err(CoreError::validation(
            "settings.auth.plex.allowed_machine_ids cannot exceed 128 entries",
            Some("content"),
        ));
    }
    let jf_url = a.jellyfin.server_url.trim();
    if !jf_url.is_empty() {
        validate_backup_clean_url(jf_url, "settings.auth.jellyfin.server_url")?;
    }
    let jf_type = a.jellyfin.server_type.trim().to_ascii_lowercase();
    if !matches!(jf_type.as_str(), "" | "jellyfin" | "emby") {
        return Err(CoreError::validation(
            "settings.auth.jellyfin.server_type must be 'jellyfin' or 'emby'",
            Some("content"),
        ));
    }
    let fa_preset = a.forward_auth.preset.trim().to_ascii_lowercase();
    let effective_preset = if fa_preset.is_empty() {
        "custom"
    } else {
        fa_preset.as_str()
    };
    if !matches!(
        effective_preset,
        "authelia" | "authentik" | "pangolin" | "tailscale" | "cloudflare" | "custom"
    ) {
        return Err(CoreError::validation(
            "settings.auth.forward_auth.preset is invalid",
            Some("content"),
        ));
    }
    for (hdr, field) in [
        (&a.forward_auth.user_header, "forward_auth.user_header"),
        (&a.forward_auth.email_header, "forward_auth.email_header"),
        (&a.forward_auth.groups_header, "forward_auth.groups_header"),
    ] {
        let trimmed = hdr.trim();
        if !trimmed.is_empty() {
            validate_forward_auth_header_backup(trimmed, field)?;
        }
    }
    if a.forward_auth.group_role_map.len() > 128 {
        return Err(CoreError::validation(
            "settings.auth.forward_auth.group_role_map cannot exceed 128 entries",
            Some("content"),
        ));
    }
    if a.forward_auth.enabled
        && effective_preset == "custom"
        && a.forward_auth.user_header.trim().is_empty()
    {
        return Err(CoreError::validation(
            "settings.auth.forward_auth.user_header is required when preset is 'custom'",
            Some("content"),
        ));
    }
    let has_external = (a.oidc.enabled && !oidc_issuer.is_empty() && !a.oidc.client_id.trim().is_empty())
        || a.plex.enabled
        || (a.jellyfin.enabled && !jf_url.is_empty())
        || a.forward_auth.enabled;
    if !a.local_auth_enabled && !has_external {
        return Err(CoreError::validation(
            "Backup settings.auth disables local authentication with no enabled external provider",
            Some("content"),
        ));
    }

    let mut role_names = Vec::new();
    for raw_role in [
        a.oidc.default_role.as_str(),
        a.plex.default_role.as_str(),
        a.jellyfin.default_role.as_str(),
        a.forward_auth.default_role.as_str(),
    ]
    .into_iter()
    .chain(a.oidc.group_role_map.values().map(String::as_str))
    .chain(a.forward_auth.group_role_map.values().map(String::as_str))
    {
        let trimmed = raw_role.trim();
        if trimmed.is_empty() {
            return Err(CoreError::validation(
                "settings.auth role name must not be empty",
                Some("content"),
            ));
        }
        role_names.push(trimmed.to_string());
    }
    Ok(role_names)
}

fn validate_automation_settings_backup(a: &AutomationSettings) -> Result<(), CoreError> {
    if !(5..=1440).contains(&a.rss_sync_interval_minutes) {
        return Err(CoreError::validation(
            "settings.automation.rss_sync_interval_minutes must be between 5 and 1440",
            Some("content"),
        ));
    }
    if !(15..=10_080).contains(&a.missing_upgrade_sweep_interval_minutes) {
        return Err(CoreError::validation(
            "settings.automation.missing_upgrade_sweep_interval_minutes must be between 15 and 10080",
            Some("content"),
        ));
    }
    if !(15..=3600).contains(&a.cdh_interval_seconds) {
        return Err(CoreError::validation(
            "settings.automation.cdh_interval_seconds must be between 15 and 3600",
            Some("content"),
        ));
    }
    if !(0..=100).contains(&a.max_concurrent_downloads) {
        return Err(CoreError::validation(
            "settings.automation.max_concurrent_downloads must be between 0 and 100",
            Some("content"),
        ));
    }
    if !(1..=43_200).contains(&a.max_stalled_mins) {
        return Err(CoreError::validation(
            "settings.automation.max_stalled_mins must be between 1 and 43200",
            Some("content"),
        ));
    }
    if !(1..=10_080).contains(&a.max_metadata_mins) {
        return Err(CoreError::validation(
            "settings.automation.max_metadata_mins must be between 1 and 10080",
            Some("content"),
        ));
    }
    if !(0..=1_000_000).contains(&a.min_download_speed_kbps) {
        return Err(CoreError::validation(
            "settings.automation.min_download_speed_kbps must be between 0 and 1000000",
            Some("content"),
        ));
    }
    if !(0..=720).contains(&a.max_download_eta_hours) {
        return Err(CoreError::validation(
            "settings.automation.max_download_eta_hours must be between 0 and 720",
            Some("content"),
        ));
    }
    if !(0..=100).contains(&a.stalled_max_progress_pct) {
        return Err(CoreError::validation(
            "settings.automation.stalled_max_progress_pct must be between 0 and 100",
            Some("content"),
        ));
    }
    if !(1..=500).contains(&a.sweep_batch_size) {
        return Err(CoreError::validation(
            "settings.automation.sweep_batch_size must be between 1 and 500",
            Some("content"),
        ));
    }
    if !(0..=720).contains(&a.sweep_cooldown_hours) {
        return Err(CoreError::validation(
            "settings.automation.sweep_cooldown_hours must be between 0 and 720",
            Some("content"),
        ));
    }
    if !(0..=1_000).contains(&a.max_auto_grabs_per_hour) {
        return Err(CoreError::validation(
            "settings.automation.max_auto_grabs_per_hour must be between 0 and 1000",
            Some("content"),
        ));
    }
    if let Some(ratio) = a.default_seed_ratio_limit
        && (!ratio.is_finite() || !(0.0..=1_000.0).contains(&ratio))
    {
        return Err(CoreError::validation(
            "settings.automation.default_seed_ratio_limit must be finite and between 0 and 1000",
            Some("content"),
        ));
    }
    if let Some(mins) = a.default_seed_time_limit_mins
        && !(0..=525_600).contains(&mins)
    {
        return Err(CoreError::validation(
            "settings.automation.default_seed_time_limit_mins must be between 0 and 525600",
            Some("content"),
        ));
    }
    if !matches!(
        a.protocol_preference.trim().to_ascii_lowercase().as_str(),
        "" | "none" | "prefer_usenet" | "usenet" | "prefer_torrent" | "torrent"
    ) {
        return Err(CoreError::validation(
            "settings.automation.protocol_preference is invalid",
            Some("content"),
        ));
    }
    if let Some(ref url) = a.cross_seed_webhook_url
        && !url.trim().is_empty()
    {
        validate_backup_clean_url(url.trim(), "settings.automation.cross_seed_webhook_url")?;
    }
    Ok(())
}

fn validate_metadata_settings_backup(m: &MetadataSettings) -> Result<(), CoreError> {
    let lang = m.language.trim();
    if lang.len() > 32 || lang.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.metadata.language is invalid",
            Some("content"),
        ));
    }
    let region = m.region.trim();
    if region.len() > 16 || region.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.metadata.region is invalid",
            Some("content"),
        ));
    }
    let ordering = m.default_episode_ordering.trim();
    if !ordering.is_empty() && EpisodeOrdering::from_str(ordering).is_err() {
        return Err(CoreError::validation(
            format!("Unsupported settings.metadata.default_episode_ordering '{ordering}'"),
            Some("content"),
        ));
    }
    if !m.tmdb_base_url.trim().is_empty() {
        validate_backup_clean_url(m.tmdb_base_url.trim(), "settings.metadata.tmdb_base_url")?;
    }
    if !m.tvdb_base_url.trim().is_empty() {
        validate_backup_clean_url(m.tvdb_base_url.trim(), "settings.metadata.tvdb_base_url")?;
    }
    if !m.mdblist_base_url.trim().is_empty() {
        validate_backup_clean_url(
            m.mdblist_base_url.trim(),
            "settings.metadata.mdblist_base_url",
        )?;
    }
    if !m.trakt_base_url.trim().is_empty() {
        validate_backup_clean_url(m.trakt_base_url.trim(), "settings.metadata.trakt_base_url")?;
    }
    let trakt_cid = m.trakt_client_id.trim();
    if trakt_cid.len() > 256 || trakt_cid.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "settings.metadata.trakt_client_id is invalid",
            Some("content"),
        ));
    }
    Ok(())
}

fn validate_media_management_backup(cfg: &MediaManagementConfig) -> Result<(), CoreError> {
    if cfg.set_permissions {
        if !is_valid_safe_unix_mode(&cfg.chmod_folder) {
            return Err(CoreError::validation(
                "media_management.chmod_folder must be a valid 3- or 4-digit octal mode",
                Some("content"),
            ));
        }
        if !is_valid_safe_unix_mode(&cfg.chmod_file) {
            return Err(CoreError::validation(
                "media_management.chmod_file must be a valid 3- or 4-digit octal mode",
                Some("content"),
            ));
        }
    }
    if cfg.recycle_bin_cleanup_days > MAX_RECYCLE_BIN_CLEANUP_DAYS {
        return Err(CoreError::validation(
            format!(
                "media_management.recycle_bin_cleanup_days cannot exceed {MAX_RECYCLE_BIN_CLEANUP_DAYS}"
            ),
            Some("content"),
        ));
    }
    if cfg.extra_file_extensions.len() > MAX_EXTENSIONS {
        return Err(CoreError::validation(
            format!("media_management.extra_file_extensions cannot exceed {MAX_EXTENSIONS} entries"),
            Some("content"),
        ));
    }
    for ext in &cfg.extra_file_extensions {
        if ext.chars().any(char::is_control) || ext.chars().count() > MAX_EXTENSION_LEN {
            return Err(CoreError::validation(
                "media_management.extra_file_extensions contains an invalid entry",
                Some("content"),
            ));
        }
    }
    for tpl in [
        &cfg.movie_folder_format,
        &cfg.movie_file_format,
        &cfg.series_folder_format,
        &cfg.season_folder_format,
        &cfg.specials_folder_format,
        &cfg.standard_episode_format,
        &cfg.daily_episode_format,
        &cfg.anime_episode_format,
    ] {
        if tpl.chars().any(char::is_control) || tpl.chars().count() > MAX_TEMPLATE_LEN {
            return Err(CoreError::validation(
                "media_management naming template contains control characters or exceeds maximum length",
                Some("content"),
            ));
        }
    }
    if let Some(ref bin) = cfg.recycle_bin_path
        && !bin.trim().is_empty()
    {
        validate_recycle_bin_path(Path::new(bin.trim()))?;
    }
    Ok(())
}

fn validate_known_setting_json(key: &str, json_text: &str) -> Result<(), CoreError> {
    if !is_allowed_setting_key(key) {
        return Err(CoreError::validation(
            format!("Backup contains unsupported setting key '{key}'"),
            Some("content"),
        ));
    }
    let parse_err = |e: serde_json::Error| {
        CoreError::validation(
            format!("Backup contains invalid JSON for setting '{key}': {e}"),
            Some("content"),
        )
    };
    match key {
        CONFIG_KEY_GENERAL => {
            let parsed = serde_json::from_str::<GeneralSettings>(json_text).map_err(parse_err)?;
            validate_general_settings_backup(&parsed)?;
        }
        CONFIG_KEY_AUTH => {
            let parsed = serde_json::from_str::<AuthSettings>(json_text).map_err(parse_err)?;
            validate_auth_settings_backup(&parsed)?;
        }
        CONFIG_KEY_AUTH_SECRETS => {
            serde_json::from_str::<AuthSecrets>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_AUTOMATION => {
            let parsed =
                serde_json::from_str::<AutomationSettings>(json_text).map_err(parse_err)?;
            validate_automation_settings_backup(&parsed)?;
        }
        CONFIG_KEY_AUTOMATION_SECRETS => {
            serde_json::from_str::<AutomationSecrets>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_METADATA => {
            let parsed = serde_json::from_str::<MetadataSettings>(json_text).map_err(parse_err)?;
            validate_metadata_settings_backup(&parsed)?;
        }
        CONFIG_KEY_METADATA_SECRETS => {
            serde_json::from_str::<MetadataSecrets>(json_text).map_err(parse_err)?;
        }
        CONFIG_KEY_MEDIA_MANAGEMENT => {
            let parsed =
                serde_json::from_str::<MediaManagementConfig>(json_text).map_err(parse_err)?;
            validate_media_management_backup(&parsed)?;
        }
        CONFIG_KEY_HYGIENE_POLICY => {
            let parsed = serde_json::from_str::<HygienePolicy>(json_text).map_err(parse_err)?;
            if parsed.blocked_extensions.len() > MAX_EXTENSIONS {
                return Err(CoreError::validation(
                    format!("hygiene_policy.blocked_extensions cannot exceed {MAX_EXTENSIONS} entries"),
                    Some("content"),
                ));
            }
            for ext in &parsed.blocked_extensions {
                if ext.chars().any(char::is_control) || ext.chars().count() > MAX_EXTENSION_LEN {
                    return Err(CoreError::validation(
                        "hygiene_policy.blocked_extensions contains an invalid entry",
                        Some("content"),
                    ));
                }
            }
        }
        CONFIG_KEY_VERSIONS_SETTINGS => {
            serde_json::from_str::<VersionsSettings>(json_text).map_err(parse_err)?;
        }
        KEY_PROWLARR_CONFIG => {
            let parsed =
                serde_json::from_str::<ProwlarrConfigBackup>(json_text).map_err(parse_err)?;
            if !parsed.base_url.trim().is_empty() {
                validate_backup_clean_url(parsed.base_url.trim(), "prowlarr.config.base_url")?;
            }
            if parsed.tag_filter.chars().any(char::is_control)
                || parsed.tag_filter.chars().count() > 255
            {
                return Err(CoreError::validation(
                    "prowlarr.config.tag_filter is invalid",
                    Some("content"),
                ));
            }
        }
        KEY_PROWLARR_API_KEY => {
            if json_text.chars().any(char::is_control) || json_text.len() > 512 {
                return Err(CoreError::validation(
                    "prowlarr.api_key in backup is invalid",
                    Some("content"),
                ));
            }
        }
        KEY_BAD_GROUPS_FEED => {
            let parsed = serde_json::from_str::<BadGroupsFeed>(json_text).map_err(parse_err)?;
            if !matches!(
                parsed.source.trim().to_ascii_lowercase().as_str(),
                "" | "trash" | "dictionarry" | "both" | "custom"
            ) {
                return Err(CoreError::validation(
                    "quality.bad_groups_feed.source is invalid",
                    Some("content"),
                ));
            }
            if let Some(ref url) = parsed.custom_url
                && !url.trim().is_empty()
            {
                validate_backup_clean_url(url.trim(), "quality.bad_groups_feed.custom_url")?;
            }
            if parsed.groups.len() > 2_000 {
                return Err(CoreError::validation(
                    "quality.bad_groups_feed.groups cannot exceed 2000 entries",
                    Some("content"),
                ));
            }
            for g in &parsed.groups {
                if g.chars().any(char::is_control) || g.chars().count() > 128 {
                    return Err(CoreError::validation(
                        "quality.bad_groups_feed.groups contains an invalid entry",
                        Some("content"),
                    ));
                }
            }
        }
        KEY_PLEX_CLIENT_ID => {
            if json_text.chars().any(char::is_control) || json_text.len() > 128 {
                return Err(CoreError::validation(
                    "auth.plex_client_id in backup is invalid",
                    Some("content"),
                ));
            }
        }
        CONFIG_KEY_CALENDAR_FEED_TOKEN => {
            if json_text.trim().is_empty()
                || json_text.chars().any(char::is_control)
                || json_text.len() > 256
            {
                return Err(CoreError::validation(
                    "auth.calendar_feed_token in backup is invalid",
                    Some("content"),
                ));
            }
        }
        CONFIG_KEY_REQUESTS_SETTINGS => {
            let parsed: RequestSettings = serde_json::from_str(json_text).map_err(|e| {
                CoreError::validation(
                    format!("Invalid requests.settings payload in backup: {e}"),
                    Some("content"),
                )
            })?;
            if parsed.movie_limit < 0 || parsed.tv_limit < 0 {
                return Err(CoreError::validation(
                    "requests.settings quota limits in backup must be >= 0",
                    Some("content"),
                ));
            }
            if !(1..=365).contains(&parsed.movie_window_days)
                || !(1..=365).contains(&parsed.tv_window_days)
            {
                return Err(CoreError::validation(
                    "requests.settings quota window_days in backup must be between 1 and 365",
                    Some("content"),
                ));
            }
            // Validate legacy plex_watchlist_sync_interval_secs if present in a pre-m0019 backup.
            if let Ok(raw_val) = serde_json::from_str::<Value>(json_text)
                && let Some(interval) = raw_val
                    .get("plex_watchlist_sync_interval_secs")
                    .and_then(Value::as_i64)
                && !(300..=86_400).contains(&interval)
            {
                return Err(CoreError::validation(
                    "requests.settings plex_watchlist_sync_interval_secs in backup must be between 300 and 86400",
                    Some("content"),
                ));
            }
        }
        CONFIG_KEY_WATCHLIST_SETTINGS => {
            let parsed: WatchlistSettings = serde_json::from_str(json_text).map_err(|e| {
                CoreError::validation(
                    format!("Invalid watchlist.settings payload in backup: {e}"),
                    Some("content"),
                )
            })?;
            if !(300..=86_400).contains(&parsed.plex_watchlist_sync_interval_secs) {
                return Err(CoreError::validation(
                    "watchlist.settings plex_watchlist_sync_interval_secs in backup must be between 300 and 86400",
                    Some("content"),
                ));
            }
        }
        CONFIG_KEY_QUALITY_GITHUB_TOKEN => {
            if json_text.chars().any(char::is_control) || json_text.len() > 512 {
                return Err(CoreError::validation(
                    "settings.quality.github_token in backup is invalid",
                    Some("content"),
                ));
            }
        }
        KEY_BUILTIN_QUALITY_SEEDED
        | KEY_ANIME_QUALITY_SEEDED
        | KEY_SIMPLE_STAGE_GROUPS_BACKFILLED
        | KEY_SERIES_ROLLUPS_V2_BACKFILLED => {
            if !matches!(json_text.trim(), "true" | "false" | "1" | "0") {
                return Err(CoreError::validation(
                    format!("Backup seed flag '{key}' has invalid value"),
                    Some("content"),
                ));
            }
        }
        _ => {
            return Err(CoreError::validation(
                format!("Backup contains unsupported setting key '{key}'"),
                Some("content"),
            ));
        }
    }
    Ok(())
}

impl SystemService {
    pub async fn list_backups(&self) -> Result<Vec<BackupEntryView>, CoreError> {
        let dir = self.backup_dir.clone();
        tokio::task::spawn_blocking(move || {
            if !dir.exists() {
                return Ok::<Vec<BackupEntryView>, CoreError>(Vec::new());
            }
            let mut out = Vec::new();
            for entry in std::fs::read_dir(&dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed reading backup dir: {e}"))
                })?
                .flatten()
            {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_file() || ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !fname.ends_with(".json") || fname.starts_with('.') {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    let created_at = meta
                        .modified()
                        .ok()
                        .map(DateTime::<Utc>::from)
                        .unwrap_or_else(Utc::now);
                    out.push(BackupEntryView {
                        filename: fname.to_string(),
                        size_bytes: meta.len(),
                        created_at,
                    });
                }
            }
            out.sort_by(|a, b| {
                b.created_at
                    .cmp(&a.created_at)
                    .then_with(|| b.filename.cmp(&a.filename))
            });
            Ok(out)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("list_backups join failed: {e}")))?
    }

    pub async fn create_backup(
        &self,
        label: Option<&str>,
    ) -> Result<BackupEntryView, CoreError> {
        let setting_rows = settings::Entity::find()
            .all(self.db.read().conn())
            .await?;
        let now = Utc::now();
        let snapshot = BackupSnapshot {
            schema_version: SUPPORTED_BACKUP_SCHEMA_VERSION,
            created_at: now,
            marquee_version: env!("CARGO_PKG_VERSION").to_string(),
            settings: setting_rows
                .into_iter()
                .filter(|r| {
                    find_setting_descriptor(&r.key)
                        .is_none_or(|d| d.backup_policy == BackupPolicy::Include)
                })
                .map(|r| BackupSettingRow {
                    key: r.key,
                    schema_version: r.schema_version,
                    value_text: r.value_text,
                    encrypted: r.encrypted,
                })
                .collect(),
        };
        let bytes = serde_json::to_vec_pretty(&snapshot)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Failed serializing backup: {e}")))?;

        let suffix = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-backup-{}{suffix}-{unique_tag}.json",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let fname_clone = filename.clone();

        let size_bytes = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed creating backup dir: {e}"))
            })?;
            let final_path = dir.join(&fname_clone);
            // `tempfile::Builder` creates the staging file with `0600` permissions on Unix and
            // unlinks it automatically on drop if writing, syncing, or renaming fails.
            let mut tmp = tempfile::Builder::new()
                .prefix(&format!(".{fname_clone}."))
                .suffix(".tmp")
                .tempfile_in(&dir)
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed creating backup file: {e}"))
                })?;
            use std::io::Write;
            tmp.as_file_mut()
                .write_all(&bytes)
                .and_then(|()| tmp.as_file_mut().sync_all())
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Failed writing backup file: {e}"))
                })?;
            let tmp_path = tmp.into_temp_path();
            crate::media_fs::rename_noreplace(tmp_path.as_ref(), &final_path).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed finalizing backup file: {e}"))
            })?;
            // Rename succeeded; disarm TempPath so drop does not attempt to unlink the moved path.
            let _ = tmp_path.keep();
            let _ = crate::media_fs::sync_parent_dir(&final_path);
            Ok::<u64, CoreError>(bytes.len() as u64)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("create_backup join failed: {e}")))??;

        tracing::info!(
            filename = %filename,
            size_bytes,
            "created configuration backup"
        );

        Ok(BackupEntryView {
            filename,
            size_bytes,
            created_at: now,
        })
    }

    /// Creates an online, crash-safe full SQLite database snapshot in `backup_dir` using
    /// `VACUUM INTO`, tightened to `0600`, synced, atomically renamed (`RENAME_NOREPLACE`),
    /// and parent-directory `fsync`'d.
    pub async fn create_database_backup(
        &self,
        label: Option<&str>,
    ) -> Result<BackupEntryView, CoreError> {
        if self.db.engine() != marquee_db::DbEngine::Sqlite {
            return Err(CoreError::validation(
                "Online SQLite database snapshots are only available on SQLite backends; use pg_dump for PostgreSQL",
                None::<&str>,
            ));
        }

        let now = Utc::now();
        let suffix = label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                    .take(40)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        let unique_tag = &Uuid::new_v4().simple().to_string()[..6];
        let filename = format!(
            "marquee-db-{}{suffix}-{unique_tag}.sqlite",
            now.format("%Y%m%d-%H%M%S")
        );
        let dir = self.backup_dir.clone();
        let dir_for_mkdir = dir.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&dir_for_mkdir).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Failed creating backup dir: {e}"))
            })?;
            // Tighten backup_dir to 0700 before SQLite writes the snapshot so no other local
            // user can read the temporary database file during VACUUM INTO.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &dir_for_mkdir,
                    std::fs::Permissions::from_mode(0o700),
                );
            }
            Ok::<(), CoreError>(())
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("create_database_backup join failed: {e}")))??;

        let tmp_path = dir.join(format!(".{filename}.{}.tmp", Uuid::new_v4().simple()));
        let final_path = dir.join(&filename);

        if let Err(err) = self.db.vacuum_into_sqlite(&tmp_path).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(CoreError::Internal(err));
        }

        let tmp_for_finalize = tmp_path.clone();
        let final_for_finalize = final_path.clone();
        let size_bytes = tokio::task::spawn_blocking(move || {
            let finalize = (|| -> Result<u64, CoreError> {
                let file = crate::media_fs::open_regular_file_nofollow(&tmp_for_finalize).map_err(
                    |e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed opening SQLite snapshot temp file: {e}"
                        ))
                    },
                )?;
                #[cfg(unix)]
                {
                    let _ = rustix::fs::fchmod(
                        &file,
                        rustix::fs::Mode::from_bits_truncate(0o600),
                    );
                }
                let len = file
                    .metadata()
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed reading SQLite snapshot metadata: {e}"
                        ))
                    })?
                    .len();
                file.sync_all().map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!(
                        "Failed syncing SQLite snapshot file: {e}"
                    ))
                })?;
                drop(file);
                crate::media_fs::rename_noreplace(&tmp_for_finalize, &final_for_finalize)
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed finalizing SQLite snapshot file: {e}"
                        ))
                    })?;
                let _ = crate::media_fs::sync_parent_dir(&final_for_finalize);
                Ok(len)
            })();
            if finalize.is_err() {
                let _ = std::fs::remove_file(&tmp_for_finalize);
            }
            finalize
        })
        .await
        .map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "create_database_backup finalize join failed: {e}"
            ))
        })??;

        tracing::info!(
            filename = %filename,
            size_bytes,
            "created online SQLite database snapshot"
        );

        Ok(BackupEntryView {
            filename,
            size_bytes,
            created_at: now,
        })
    }

    pub async fn delete_backup(&self, filename: &str) -> Result<(), CoreError> {
        let safe = validate_safe_filename(filename)?;
        if !safe.ends_with(".json") {
            return Err(CoreError::validation(
                "Backup filename must end with .json",
                Some("filename"),
            ));
        }
        let dir = self.backup_dir.clone();
        let safe_for_log = safe.clone();
        tokio::task::spawn_blocking(move || {
            remove_confined_regular_file(&dir, &safe, "Backup")
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("delete_backup join failed: {e}")))??;
        tracing::info!(filename = %safe_for_log, "deleted configuration backup");
        Ok(())
    }

    pub async fn read_backup_bytes(&self, filename: &str) -> Result<Vec<u8>, CoreError> {
        let safe = validate_safe_filename(filename)?;
        if !safe.ends_with(".json") {
            return Err(CoreError::validation(
                "Backup filename must end with .json",
                Some("filename"),
            ));
        }
        let dir = self.backup_dir.clone();
        tokio::task::spawn_blocking(move || {
            read_confined_file_bounded(&dir, &safe, MAX_BACKUP_BYTES, "Backup")
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("read_backup_bytes join failed: {e}")))?
    }

    pub async fn restore_backup_bytes(
        &self,
        filename: &str,
        raw: &[u8],
    ) -> Result<BackupRestoreSummary, CoreError> {
        let safe = validate_safe_filename(filename)?;
        if raw.len() as u64 > MAX_BACKUP_BYTES {
            return Err(CoreError::validation(
                format!("Backup exceeds maximum allowed size ({MAX_BACKUP_BYTES} bytes)"),
                Some("content"),
            ));
        }
        let snapshot: BackupSnapshot = serde_json::from_slice(raw).map_err(|e| {
            CoreError::validation(format!("Invalid backup JSON: {e}"), Some("content"))
        })?;
        self.apply_backup_snapshot(safe, snapshot).await
    }

    async fn apply_backup_snapshot(
        &self,
        filename: String,
        mut snapshot: BackupSnapshot,
    ) -> Result<BackupRestoreSummary, CoreError> {
        if snapshot.schema_version != SUPPORTED_BACKUP_SCHEMA_VERSION {
            return Err(CoreError::validation(
                format!(
                    "Unsupported backup schema_version {} (expected {SUPPORTED_BACKUP_SCHEMA_VERSION})",
                    snapshot.schema_version
                ),
                Some("content"),
            ));
        }
        if snapshot.settings.len() > MAX_BACKUP_SETTINGS {
            return Err(CoreError::validation(
                format!(
                    "Backup contains {} settings, exceeding the maximum allowed ({MAX_BACKUP_SETTINGS})",
                    snapshot.settings.len()
                ),
                Some("content"),
            ));
        }

        let mut seen_keys: HashSet<String> = HashSet::with_capacity(snapshot.settings.len());
        let mut auth_role_names: Vec<String> = Vec::new();
        let mut recycle_bin_to_check: Option<String> = None;

        for row in &mut snapshot.settings {
            let key = row.key.trim();
            if key.is_empty()
                || key.len() > MAX_SETTING_KEY_LEN
                || key != row.key
                || key.chars().any(char::is_control)
            {
                return Err(CoreError::validation(
                    format!("Backup contains an invalid setting key '{}'", row.key),
                    Some("content"),
                ));
            }
            if !is_allowed_setting_key(key) {
                return Err(CoreError::validation(
                    format!("Backup contains unsupported setting key '{key}'"),
                    Some("content"),
                ));
            }
            if !seen_keys.insert(key.to_string()) {
                return Err(CoreError::validation(
                    format!("Backup contains duplicate setting key '{key}'"),
                    Some("content"),
                ));
            }
            if row.schema_version < 1 {
                return Err(CoreError::validation(
                    format!("Backup setting '{key}' has invalid schema_version"),
                    Some("content"),
                ));
            }
            let requires_encryption = is_secret_setting_key(key);
            if requires_encryption && !row.encrypted {
                return Err(CoreError::validation(
                    format!(
                        "Secret setting '{key}' in backup must be encrypted; refusing plaintext overwrite"
                    ),
                    Some("content"),
                ));
            }
            if !requires_encryption && row.encrypted {
                return Err(CoreError::validation(
                    format!(
                        "Non-secret setting '{key}' in backup must not be marked encrypted"
                    ),
                    Some("content"),
                ));
            }
            if row.encrypted {
                let decrypted = self
                    .config
                    .decrypt_setting_value(key, &row.value_text)
                    .map_err(|_| {
                        CoreError::validation(
                            format!(
                                "Encrypted setting '{key}' in backup cannot be decrypted with the current SECRET_KEY"
                            ),
                            Some("filename"),
                        )
                    })?;
                validate_known_setting_json(key, decrypted.expose_secret())?;
            } else {
                validate_known_setting_json(key, &row.value_text)?;
            }

            if key == CONFIG_KEY_MEDIA_MANAGEMENT {
                let mut mm: MediaManagementConfig =
                    serde_json::from_str(&row.value_text).map_err(|e| {
                        CoreError::validation(
                            format!("Backup contains invalid JSON for setting '{key}': {e}"),
                            Some("content"),
                        )
                    })?;
                if let Some(ref bin) = mm.recycle_bin_path
                    && !bin.trim().is_empty()
                {
                    recycle_bin_to_check = Some(bin.trim().to_string());
                }
                if is_read_only_env_locked() && !mm.read_only_mode {
                    mm.read_only_mode = true;
                    row.value_text = serde_json::to_string(&mm).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed re-serializing env-locked media_management setting: {e}"
                        ))
                    })?;
                }
            } else if key == CONFIG_KEY_AUTH {
                let auth_cfg: AuthSettings =
                    serde_json::from_str(&row.value_text).map_err(|e| {
                        CoreError::validation(
                            format!("Backup contains invalid JSON for setting '{key}': {e}"),
                            Some("content"),
                        )
                    })?;
                auth_role_names = validate_auth_settings_backup(&auth_cfg)?;
            }
        }

        if let Some(ref bin) = recycle_bin_to_check {
            let bin_path = Path::new(bin);
            validate_recycle_bin_path_async(bin_path).await?;
            let bin_for_check = bin.clone();
            let dd = self.data_dir.clone();
            tokio::task::spawn_blocking(move || {
                validate_non_root_non_system_path(&bin_for_check, Some(&dd), "recycle_bin_path")
            })
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("recycle_bin data_dir check panicked: {e}"))
            })??;
            let all_roots = root_folders::Entity::find()
                .all(self.db.read().conn())
                .await?;
            for rf in &all_roots {
                ensure_recycle_bin_disjoint_from_root_async(
                    bin_path,
                    Path::new(&rf.path),
                    "recycle_bin_path",
                )
                .await?;
            }
        }

        if !auth_role_names.is_empty() {
            let unique_roles: Vec<String> = auth_role_names
                .iter()
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let found_roles: HashSet<String> = roles::Entity::find()
                .filter(roles::Column::Name.is_in(unique_roles))
                .all(self.db.read().conn())
                .await?
                .into_iter()
                .map(|r| r.name)
                .collect();
            for role_name in &auth_role_names {
                if !found_roles.contains(role_name) {
                    return Err(CoreError::validation(
                        format!(
                            "Backup settings.auth references unknown role '{role_name}'"
                        ),
                        Some("content"),
                    ));
                }
            }
        }

        let now = Utc::now().fixed_offset();
        let count = snapshot.settings.len();
        self.db
            .write_tx(|tx| {
                let rows = snapshot.settings.clone();
                Box::pin(async move {
                    for row in rows {
                        let model = settings::ActiveModel {
                            key: Set(row.key),
                            schema_version: Set(row.schema_version),
                            value_text: Set(row.value_text),
                            encrypted: Set(row.encrypted),
                            updated_at: Set(now),
                        };
                        settings::Entity::insert(model)
                            .on_conflict(
                                OnConflict::column(settings::Column::Key)
                                    .update_columns([
                                        settings::Column::SchemaVersion,
                                        settings::Column::ValueText,
                                        settings::Column::Encrypted,
                                        settings::Column::UpdatedAt,
                                    ])
                                    .to_owned(),
                            )
                            .exec_without_returning(tx)
                            .await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await?;

        self.config.invalidate_all();

        if seen_keys.contains(CONFIG_KEY_AUTOMATION) {
            let restored_automation = self.settings.get_automation().await?;
            self.settings
                .sync_automation_schedules(&restored_automation)
                .await?;
        }
        if seen_keys.contains(CONFIG_KEY_WATCHLIST_SETTINGS) {
            let restored_wl: WatchlistSettings = self
                .config
                .get_json(CONFIG_KEY_WATCHLIST_SETTINGS)
                .await?
                .map(|(_, v)| v)
                .unwrap_or_default();
            JobEngine::sync_schedule_db(
                &self.db,
                JOB_PLEX_WATCHLIST_SYNC,
                restored_wl.plex_watchlist_sync_enabled,
                restored_wl.plex_watchlist_sync_interval_secs,
            )
            .await?;
        } else if seen_keys.contains(CONFIG_KEY_REQUESTS_SETTINGS)
            && let Some(raw_req) = self.config.get_raw(CONFIG_KEY_REQUESTS_SETTINGS).await?
            && let Ok(val) = serde_json::from_str::<Value>(&raw_req)
            && (val.get("plex_watchlist_sync_enabled").is_some()
                || val.get("plex_watchlist_sync_interval_secs").is_some())
        {
            // Backwards-compatible migration for pre-m0019 backup snapshots.
            let migrated = WatchlistSettings {
                plex_watchlist_sync_enabled: val
                    .get("plex_watchlist_sync_enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                plex_watchlist_sync_interval_secs: val
                    .get("plex_watchlist_sync_interval_secs")
                    .and_then(Value::as_i64)
                    .unwrap_or(1800)
                    .clamp(300, 86_400) as i32,
            };
            self.config
                .set_json(CONFIG_KEY_WATCHLIST_SETTINGS, &migrated, 1)
                .await?;
            JobEngine::sync_schedule_db(
                &self.db,
                JOB_PLEX_WATCHLIST_SYNC,
                migrated.plex_watchlist_sync_enabled,
                migrated.plex_watchlist_sync_interval_secs,
            )
            .await?;
        }

        tracing::info!(
            filename = %filename,
            settings_restored = count,
            "restored configuration backup"
        );

        Ok(BackupRestoreSummary {
            filename,
            settings_restored: count,
        })
    }

    pub async fn restore_backup(&self, filename: &str) -> Result<BackupRestoreSummary, CoreError> {
        let raw = self.read_backup_bytes(filename).await?;
        self.restore_backup_bytes(filename, &raw).await
    }
}

/// Scheduled/on-demand job handler for `config_backup`.
pub struct ConfigBackupJobHandler;

#[async_trait]
impl JobHandler for ConfigBackupJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        let label = ctx.payload.get("label").and_then(Value::as_str);
        let entry = ctx.runtime.system.create_backup(label).await?;
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Config backup cancelled");
        }
        Ok(Some(json!({
            "filename": entry.filename,
            "size_bytes": entry.size_bytes,
            "created_at": entry.created_at,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_known_setting_json_enforces_allowlist_and_semantic_validation() {
        // Valid known settings
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, r#"{"instance_name":"Ok"}"#).is_ok());
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                &serde_json::to_string(&MediaManagementConfig::default()).unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_HYGIENE_POLICY,
                &serde_json::to_string(&HygienePolicy::default()).unwrap()
            )
            .is_ok()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_VERSIONS_SETTINGS,
                &serde_json::to_string(&VersionsSettings::default()).unwrap()
            )
            .is_ok()
        );
        assert!(validate_known_setting_json(KEY_BUILTIN_QUALITY_SEEDED, "true").is_ok());
        assert!(validate_known_setting_json(KEY_PROWLARR_API_KEY, "api-key-value-123").is_ok());

        // Unknown / disallowed keys rejected
        assert!(validate_known_setting_json("custom.raw_key", "plain-string").is_err());
        assert!(validate_known_setting_json("evil.injected", "{}").is_err());

        // Corrupt JSON rejected
        assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, "not-json").is_err());
        assert!(
            validate_known_setting_json(CONFIG_KEY_AUTH, r#"{"local_auth_enabled":"bad"}"#).is_err()
        );

        // Semantic validation for general (wildcard CIDR, bad CSP, bad log level)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","trusted_proxies":["0.0.0.0/0"]}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","frame_ancestors":"*"}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_GENERAL,
                r#"{"instance_name":"Ok","log_level":"bogus"}"#
            )
            .is_err()
        );

        // Semantic validation for auth (lockout prevention & invalid header)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_AUTH,
                r#"{"local_auth_enabled":false,"session_lifetime_days":30}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_AUTH,
                r#"{"local_auth_enabled":true,"session_lifetime_days":30,"forward_auth":{"enabled":true,"preset":"custom","user_header":"X-Forwarded-For"}}"#
            )
            .is_err()
        );

        // Semantic validation for media_management (bad chmod & forbidden recycle bin)
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                r#"{"set_permissions":true,"chmod_folder":"4777","chmod_file":"644"}"#
            )
            .is_err()
        );
        assert!(
            validate_known_setting_json(
                CONFIG_KEY_MEDIA_MANAGEMENT,
                r#"{"recycle_bin_path":"/etc"}"#
            )
            .is_err()
        );

        // Secret key classifier catches prowlarr.api_key and auth.calendar_feed_token in addition to *.secrets
        assert!(is_secret_setting_key(KEY_PROWLARR_API_KEY));
        assert!(is_secret_setting_key(CONFIG_KEY_CALENDAR_FEED_TOKEN));
        assert!(is_secret_setting_key(CONFIG_KEY_AUTH_SECRETS));
        assert!(!is_secret_setting_key(CONFIG_KEY_GENERAL));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn create_backup_creates_file_with_0600_mode() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use marquee_integrations::http::HttpClientFactory;
        use tempfile::TempDir;
        use crate::config_store::ConfigStore;
        use crate::crypto::{SecretKey, SecretKeySource};
        use crate::settings::SettingsService;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("backup_perm.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );

        let entry = sys.create_backup(Some("permcheck")).await.unwrap();
        let meta = std::fs::symlink_metadata(sys.backup_dir().join(&entry.filename)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);

        let db_entry = sys.create_database_backup(Some("snap")).await.unwrap();
        assert!(db_entry.filename.ends_with(".sqlite"));
        assert!(db_entry.size_bytes > 0);
        let db_snap_path = sys.backup_dir().join(&db_entry.filename);
        let db_meta = std::fs::symlink_metadata(&db_snap_path).unwrap();
        assert_eq!(db_meta.permissions().mode() & 0o777, 0o600);
        // Verify the snapshot opens cleanly as a standalone SQLite database.
        let snap_url = marquee_db::pools::sqlite_url_for_path(&db_snap_path);
        let snap_pools = marquee_db::DbPools::connect_and_migrate(&snap_url).await.unwrap();
        snap_pools.close_gracefully().await;
    }

    #[test]
    fn setting_descriptors_have_unique_keys_and_consistent_encryption_flags() {
        let mut seen = HashSet::new();
        for desc in setting_descriptors() {
            assert!(
                seen.insert(desc.key),
                "duplicate SettingDescriptor key '{}'",
                desc.key
            );
            if desc.key.ends_with(".secrets") {
                assert!(
                    desc.encrypted,
                    "secret key '{}' must be marked encrypted",
                    desc.key
                );
            }
        }
        assert!(find_setting_descriptor(CONFIG_KEY_GENERAL).is_some());
        assert!(find_setting_descriptor(KEY_PLEX_CLIENT_ID).is_some());
    }

    #[tokio::test]
    async fn backup_download_delete_and_restore_reject_traversal_symlinks_and_oversized_payloads() {
        use std::sync::Arc;
        use tempfile::TempDir;
        use crate::{ConfigStore, SecretKeySource, SettingsService};

        let dir = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let outside_secret = outside.path().join("secret.json");
        std::fs::write(
            &outside_secret,
            r#"{"schema_version":1,"marquee_version":"2.0.0","created_at":"2026-01-01T00:00:00Z","settings":[]}"#,
        )
        .unwrap();

        let db_path = dir.path().join("backup_sec.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(
            cfg.clone(),
            marquee_integrations::http::HttpClientFactory::new_default(),
        );
        let sys = SystemService::new(
            pools,
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );
        std::fs::create_dir_all(sys.backup_dir()).unwrap();

        // 1. Traversal, backslash, absolute path, hidden file, and NUL byte filenames rejected
        for bad in [
            "../secret.json",
            "..\\secret.json",
            "/etc/passwd.json",
            ".hidden.json",
            "foo\0bar.json",
            "nested/backup.json",
            "not-json.txt",
        ] {
            assert!(
                matches!(sys.read_backup_bytes(bad).await, Err(CoreError::Validation { .. })),
                "read_backup_bytes should reject '{bad}'"
            );
            assert!(
                matches!(sys.delete_backup(bad).await, Err(CoreError::Validation { .. })),
                "delete_backup should reject '{bad}'"
            );
        }

        // 2. Symlink inside backups/ pointing outside backup_dir is rejected on read and delete
        #[cfg(unix)]
        {
            let link_path = sys.backup_dir().join("escape.json");
            std::os::unix::fs::symlink(&outside_secret, &link_path).unwrap();
            assert!(
                matches!(
                    sys.read_backup_bytes("escape.json").await,
                    Err(CoreError::Validation { .. })
                ),
                "read_backup_bytes must reject symlink escaping backup_dir"
            );
            assert!(
                matches!(
                    sys.delete_backup("escape.json").await,
                    Err(CoreError::Validation { .. })
                ),
                "delete_backup must reject symlink escaping backup_dir"
            );
            assert!(outside_secret.exists(), "outside target must remain untouched");
        }

        // 3. Oversized backup upload payload exceeding MAX_BACKUP_BYTES is rejected
        let oversized = vec![b' '; (MAX_BACKUP_BYTES as usize) + 1];
        assert!(
            matches!(
                sys.restore_backup_bytes("upload.json", &oversized).await,
                Err(CoreError::Validation { .. })
            ),
            "restore_backup_bytes must reject payloads exceeding MAX_BACKUP_BYTES"
        );
    }
}

/// Summary of rows re-encrypted by [`rotate_database_secret_key`].
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct KeyRotationSummary {
    pub settings: usize,
    pub indexers: usize,
    pub download_clients: usize,
    pub pending_delayed_grabs: usize,
    pub media_servers: usize,
    pub notification_channels: usize,
    pub user_identities: usize,
    pub user_watchlist_links: usize,
    pub user_invites: usize,
    pub import_lists: usize,
    pub user_calendar_tokens: usize,
}

impl KeyRotationSummary {
    pub fn total(&self) -> usize {
        self.settings
            + self.indexers
            + self.download_clients
            + self.pending_delayed_grabs
            + self.media_servers
            + self.notification_channels
            + self.user_identities
            + self.user_watchlist_links
            + self.user_invites
            + self.import_lists
            + self.user_calendar_tokens
    }
}

fn decrypt_any_aad(
    reader_key: &crate::crypto::SecretKey,
    ciphertext: &str,
    primary_aad: &[u8],
    fallback_aads: &[&[u8]],
) -> Result<secrecy::SecretString, CoreError> {
    if let Ok(plain) = reader_key.decrypt_with_aad(ciphertext, primary_aad) {
        return Ok(plain);
    }
    for aad in fallback_aads {
        if let Ok(plain) = reader_key.decrypt_with_aad(ciphertext, aad) {
            return Ok(plain);
        }
    }
    reader_key
        .decrypt_with_aad(ciphertext, primary_aad)
        .map_err(CoreError::from)
}

/// Atomically re-encrypts every AEAD-encrypted database column from `old_key` (or already-rotated
/// `new_key`) onto `new_key` using each table's canonical per-row AAD inside one `write_tx`.
pub async fn rotate_database_secret_key(
    db: &DbPools,
    old_key: &crate::crypto::SecretKey,
    new_key: &crate::crypto::SecretKey,
) -> Result<KeyRotationSummary, CoreError> {
    let reader_key = new_key.clone().with_previous(old_key.clone());
    let new_key_owned = new_key.clone();

    db.write_tx(|tx| {
        let reader_key = reader_key.clone();
        let new_key = new_key_owned.clone();
        Box::pin(async move {
            let mut summary = KeyRotationSummary::default();

            // 1. settings (encrypted = true)
            let enc_settings = settings::Entity::find()
                .filter(settings::Column::Encrypted.eq(true))
                .all(tx)
                .await?;
            for row in enc_settings {
                let aad = format!("setting:{}", row.key).into_bytes();
                let plain = decrypt_any_aad(&reader_key, &row.value_text, &aad, &[b""])?;
                let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                let mut am: settings::ActiveModel = row.into();
                am.value_text = Set(reenc);
                am.update(tx).await?;
                summary.settings += 1;
            }

            // 2. indexers (api_key_enc, plus enc:-prefixed base_url and additional_params)
            for row in indexers::Entity::find().all(tx).await? {
                let row_id = row.id;
                let mut changed = false;
                let mut am: indexers::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.api_key_enc
                    && !ct.is_empty()
                {
                    let aad = format!("indexers:api_key_enc:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.api_key_enc = Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Some(ct) = row.base_url.strip_prefix("enc:") {
                    let aad = format!("indexers:base_url:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.base_url = Set(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    ));
                    changed = true;
                }
                if let Some(ref raw_params) = row.additional_params
                    && let Some(ct) = raw_params.strip_prefix("enc:")
                {
                    let aad = format!("indexers:additional_params:{row_id}").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    am.additional_params = Set(Some(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    )));
                    changed = true;
                }
                if changed {
                    am.update(tx).await?;
                    summary.indexers += 1;
                }
            }

            // 3. download_clients (secret_enc)
            for row in download_clients::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.secret_enc
                    && !ct.is_empty()
                {
                    let aad = format!("download_clients:secret_enc:{}", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: download_clients::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.download_clients += 1;
                }
            }

            // 4. pending_delayed_grabs (download_url_enc)
            for row in pending_delayed_grabs::Entity::find().all(tx).await? {
                if !row.download_url_enc.is_empty() {
                    let aad =
                        format!("pending_delayed_grabs:download_url_enc:{}", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, &row.download_url_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: pending_delayed_grabs::ActiveModel = row.into();
                    am.download_url_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.pending_delayed_grabs += 1;
                }
            }

            // 5. media_servers (api_token_enc)
            for row in media_servers::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.api_token_enc
                    && !ct.is_empty()
                {
                    let aad = format!("media_servers:{}:api_token", row.id).into_bytes();
                    let plain = decrypt_any_aad(
                        &reader_key,
                        ct,
                        &aad,
                        &[b"marquee:media_server:api_token"],
                    )?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: media_servers::ActiveModel = row.into();
                    am.api_token_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.media_servers += 1;
                }
            }

            // 6. notification_channels (secret_config_enc + enc:-prefixed config_json.url)
            for row in notification_channels::Entity::find().all(tx).await? {
                let row_id = row.id;
                let mut changed = false;
                let mut am: notification_channels::ActiveModel = row.clone().into();
                if let Some(ref ct) = row.secret_config_enc
                    && !ct.is_empty()
                {
                    let aad = format!("notification_channels:{row_id}:secret_config").into_bytes();
                    let plain = decrypt_any_aad(
                        &reader_key,
                        ct,
                        &aad,
                        &[b"marquee:notification_channel:secret_config"],
                    )?;
                    am.secret_config_enc =
                        Set(Some(new_key.encrypt_with_aad(plain.expose_secret(), &aad)?));
                    changed = true;
                }
                if let Ok(mut cfg) = serde_json::from_str::<
                    marquee_integrations::notifications::ChannelPublicConfig,
                >(&row.config_json)
                    && let Some(ref u) = cfg.url
                    && let Some(ct) = u.strip_prefix("enc:")
                {
                    let aad = format!("notification_channels:{row_id}:config_url").into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    cfg.url = Some(format!(
                        "enc:{}",
                        new_key.encrypt_with_aad(plain.expose_secret(), &aad)?
                    ));
                    am.config_json = Set(serde_json::to_string(&cfg).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Failed re-serializing notification config: {e}"
                        ))
                    })?);
                    changed = true;
                }
                if changed {
                    am.update(tx).await?;
                    summary.notification_channels += 1;
                }
            }

            // 7. user_identities (access_token_enc)
            for row in user_identities::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.access_token_enc
                    && !ct.is_empty()
                {
                    let aad = format!("user_identities:{}:access_token", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_identities::ActiveModel = row.into();
                    am.access_token_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.user_identities += 1;
                }
            }

            // 8. user_watchlist_links (api_key_enc)
            for row in user_watchlist_links::Entity::find().all(tx).await? {
                if !row.api_key_enc.is_empty() {
                    let aad = if row.provider == "trakt" {
                        format!("user_watchlist_links:{}:trakt:oauth_token", row.user_id)
                            .into_bytes()
                    } else {
                        format!(
                            "user_watchlist_links:{}:{}:api_key",
                            row.user_id, row.provider
                        )
                        .into_bytes()
                    };
                    let legacy = format!("user_identity:{}:{}", row.user_id, row.provider);
                    let plain =
                        decrypt_any_aad(&reader_key, &row.api_key_enc, &aad, &[legacy.as_bytes()])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_watchlist_links::ActiveModel = row.into();
                    am.api_key_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_watchlist_links += 1;
                }
            }

            // 9. user_invites (code_enc)
            for row in user_invites::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.code_enc
                    && !ct.is_empty()
                {
                    let aad = format!("user_invites:{}:code", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_invites::ActiveModel = row.into();
                    am.code_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.user_invites += 1;
                }
            }

            // 10. import_lists (secret_enc)
            for row in import_lists::Entity::find().all(tx).await? {
                if let Some(ref ct) = row.secret_enc
                    && !ct.is_empty()
                {
                    let aad = format!("import_list:{}:secret", row.id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, ct, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(reenc));
                    am.update(tx).await?;
                    summary.import_lists += 1;
                }
            }

            // 11. user_calendar_tokens (token_enc)
            for row in user_calendar_tokens::Entity::find().all(tx).await? {
                if !row.token_enc.is_empty() {
                    let aad = format!("user_calendar_tokens:{}", row.user_id).into_bytes();
                    let plain = decrypt_any_aad(&reader_key, &row.token_enc, &aad, &[])?;
                    let reenc = new_key.encrypt_with_aad(plain.expose_secret(), &aad)?;
                    let mut am: user_calendar_tokens::ActiveModel = row.into();
                    am.token_enc = Set(reenc);
                    am.update(tx).await?;
                    summary.user_calendar_tokens += 1;
                }
            }

            Ok::<KeyRotationSummary, CoreError>(summary)
        })
    })
    .await
}
