//! Domain-specific backup validation helpers (media management, Prowlarr, clean URLs).
//!
//! Owns `ProwlarrConfigBackup`, `validate_backup_clean_url`, and `validate_media_management_backup`.
//! Does *not* own core settings validators (`crate::settings`) or dispatch (`validation/mod.rs`).

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use url::Url;

use marquee_domain::naming::MediaManagementConfig;
use marquee_integrations::http::validate_base_url;

use crate::error::CoreError;
use crate::media_fs::{is_valid_chown_group, is_valid_safe_unix_mode, validate_recycle_bin_path};

pub(super) const MAX_EXTENSIONS: usize = 100;
pub(super) const MAX_EXTENSION_LEN: usize = 32;
const MAX_TEMPLATE_LEN: usize = 512;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: u32 = 3650;

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ProwlarrConfigBackup {
    #[serde(default)]
    pub(super) base_url: String,
    #[serde(default)]
    #[allow(dead_code)]
    sync_indexers: bool,
    #[serde(default)]
    #[allow(dead_code)]
    sync_download_clients: bool,
    #[serde(default)]
    pub(super) tag_filter: String,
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

pub(super) fn validate_backup_clean_url(raw: &str, field: &str) -> Result<(), CoreError> {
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

pub(super) fn validate_media_management_backup(cfg: &MediaManagementConfig) -> Result<(), CoreError> {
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
