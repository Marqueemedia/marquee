//! Semantic validation of restored configuration backup setting payloads.
//!
//! Owns `validate_known_setting_json` and per-domain schema/security validators for backup
//! restores (URLs, trusted proxies, CSP frame-ancestors, Forward-Auth headers, media paths).
//! Does *not* own DB persistence (`backups/mod.rs`) or the setting key registry (`settings_registry.rs`).

use std::net::IpAddr;
use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use marquee_domain::EpisodeOrdering;
use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::BadGroupsFeed;
use marquee_integrations::http::validate_base_url;

use crate::error::CoreError;
use crate::media_fs::{
    CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT, is_valid_chown_group,
    is_valid_safe_unix_mode, validate_recycle_bin_path,
};
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};
use crate::routing::{CONFIG_KEY_VERSIONS_SETTINGS, VersionsSettings};
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH,
    CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA,
    CONFIG_KEY_METADATA_SECRETS, EmailSecrets, EmailSettings, GeneralSettings, MetadataSecrets,
    MetadataSettings, validate_and_normalize_email_settings,
};
use crate::bootstrap::KEY_PERSONAL_LISTS_PERM_BACKFILLED;
use crate::import_lists::{
    CONFIG_KEY_IMPORT_LISTS_SETTINGS, ImportListsSettings, MAX_MAX_PERSONAL_LISTS_PER_USER,
    MIN_MAX_PERSONAL_LISTS_PER_USER,
};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, WatchlistSettings};

use super::settings_registry::{
    KEY_ANIME_QUALITY_SEEDED, KEY_BAD_GROUPS_FEED, KEY_BUILTIN_QUALITY_SEEDED,
    KEY_PLEX_CLIENT_ID, KEY_PROWLARR_API_KEY, KEY_PROWLARR_CONFIG,
    KEY_SERIES_ROLLUPS_V2_BACKFILLED, KEY_SIMPLE_STAGE_GROUPS_BACKFILLED,
    is_allowed_setting_key,
};
use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
use crate::quality::CONFIG_KEY_QUALITY_GITHUB_TOKEN;

const MAX_TRUSTED_PROXIES: usize = 64;
const MAX_EXTENSIONS: usize = 100;
const MAX_EXTENSION_LEN: usize = 32;
const MAX_TEMPLATE_LEN: usize = 512;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: u32 = 3650;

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

pub(super) fn validate_auth_settings_backup(a: &AuthSettings) -> Result<Vec<String>, CoreError> {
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
    if let Some(ref grp) = cfg.chown_group
        && !grp.trim().is_empty()
        && !is_valid_chown_group(grp)
    {
        return Err(CoreError::validation(
            "media_management.chown_group must be a valid numeric GID or group name (1-64 characters)",
            Some("content"),
        ));
    }
    if cfg.custom_colon_replacement.chars().any(char::is_control)
        || cfg.custom_colon_replacement.chars().count() > 16
    {
        return Err(CoreError::validation(
            "media_management.custom_colon_replacement contains control characters or exceeds 16 characters",
            Some("content"),
        ));
    }
    if !(-365..=365).contains(&cfg.availability_delay_days) {
        return Err(CoreError::validation(
            "media_management.availability_delay_days must be between -365 and 365",
            Some("content"),
        ));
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

pub(super) fn validate_known_setting_json(key: &str, json_text: &str) -> Result<(), CoreError> {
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
        CONFIG_KEY_EMAIL => {
            let mut parsed = serde_json::from_str::<EmailSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_email_settings(&mut parsed)?;
        }
        CONFIG_KEY_EMAIL_SECRETS => {
            serde_json::from_str::<EmailSecrets>(json_text).map_err(parse_err)?;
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
        CONFIG_KEY_IMPORT_LISTS_SETTINGS => {
            let parsed: ImportListsSettings = serde_json::from_str(json_text).map_err(|e| {
                CoreError::validation(
                    format!("Invalid import_lists.settings payload in backup: {e}"),
                    Some("content"),
                )
            })?;
            if !matches!(
                parsed.multi_user_share_prompt.as_str(),
                "pending" | "resolved"
            ) {
                return Err(CoreError::validation(
                    "import_lists.settings multi_user_share_prompt in backup must be 'pending' or 'resolved'",
                    Some("content"),
                ));
            }
            if !(MIN_MAX_PERSONAL_LISTS_PER_USER..=MAX_MAX_PERSONAL_LISTS_PER_USER)
                .contains(&parsed.max_personal_lists_per_user)
            {
                return Err(CoreError::validation(
                    format!(
                        "import_lists.settings max_personal_lists_per_user in backup must be between {MIN_MAX_PERSONAL_LISTS_PER_USER} and {MAX_MAX_PERSONAL_LISTS_PER_USER}"
                    ),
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
        | KEY_SERIES_ROLLUPS_V2_BACKFILLED
        | KEY_PERSONAL_LISTS_PERM_BACKFILLED => {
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
