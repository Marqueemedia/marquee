//! Semantic validation and normalization of restored configuration backup setting payloads.
//!
//! Owns [`validate_known_setting_json`] and dispatches core settings validation directly to
//! canonical `crate::settings` validators (zero drift), delegating domain/sidecar payloads to
//! `validation::domains`. Does *not* own DB persistence (`backups/config_restore.rs`).

mod domains;

use serde_json::Value;

use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::BadGroupsFeed;

use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
use crate::bootstrap::KEY_PERSONAL_LISTS_PERM_BACKFILLED;
use crate::error::CoreError;
use crate::import_lists::{
    CONFIG_KEY_IMPORT_LISTS_SETTINGS, ImportListsSettings, MAX_MAX_PERSONAL_LISTS_PER_USER,
    MIN_MAX_PERSONAL_LISTS_PER_USER,
};
use crate::media_fs::{CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT};
use crate::quality::CONFIG_KEY_QUALITY_GITHUB_TOKEN;
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};
use crate::routing::{CONFIG_KEY_VERSIONS_SETTINGS, VersionsSettings};
use crate::settings::{
    AuthSecrets, AuthSettings, AutomationSecrets, AutomationSettings, CONFIG_KEY_AUTH,
    CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_AUTOMATION, CONFIG_KEY_AUTOMATION_SECRETS,
    CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, CONFIG_KEY_GENERAL, CONFIG_KEY_METADATA,
    CONFIG_KEY_METADATA_SECRETS, CONFIG_KEY_MOBILE, EmailSecrets, EmailSettings, GeneralSettings,
    MetadataSecrets, MetadataSettings, MobileSettings, validate_and_normalize_auth_settings,
    validate_and_normalize_automation, validate_and_normalize_email_settings,
    validate_and_normalize_general_settings, validate_and_normalize_metadata_settings,
    validate_and_normalize_mobile_settings,
};
use crate::watchlist::{CONFIG_KEY_WATCHLIST_SETTINGS, WatchlistSettings};

use super::settings_registry::{
    KEY_ANIME_QUALITY_SEEDED, KEY_BAD_GROUPS_FEED, KEY_BUILTIN_QUALITY_SEEDED,
    KEY_PLEX_CLIENT_ID, KEY_PROWLARR_API_KEY, KEY_PROWLARR_CONFIG,
    KEY_SERIES_ROLLUPS_V2_BACKFILLED, KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED,
    KEY_SIMPLE_STAGE_GROUPS_BACKFILLED, is_allowed_setting_key,
};

use self::domains::{
    MAX_EXTENSION_LEN, MAX_EXTENSIONS, ProwlarrConfigBackup, validate_backup_clean_url,
    validate_media_management_backup,
};

pub(super) fn validate_auth_settings_backup(
    a: &mut AuthSettings,
) -> Result<Vec<String>, CoreError> {
    let checks = validate_and_normalize_auth_settings(a)?;
    Ok(checks.into_iter().map(|(_, role)| role).collect())
}

/// Validates a backup setting value and optionally returns normalized re-serialized JSON
/// so trimmed/canonicalized values (never raw untrimmed inputs) are persisted on restore.
pub(super) fn validate_known_setting_json(
    key: &str,
    json_text: &str,
) -> Result<Option<String>, CoreError> {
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
    let ser_err = |e: serde_json::Error| {
        CoreError::Internal(anyhow::anyhow!(
            "Failed normalizing backup setting '{key}': {e}"
        ))
    };

    match key {
        CONFIG_KEY_GENERAL => {
            let mut parsed =
                serde_json::from_str::<GeneralSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_general_settings(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_AUTH => {
            let mut parsed = serde_json::from_str::<AuthSettings>(json_text).map_err(parse_err)?;
            validate_auth_settings_backup(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_AUTH_SECRETS => {
            serde_json::from_str::<AuthSecrets>(json_text).map_err(parse_err)?;
            Ok(None)
        }
        CONFIG_KEY_AUTOMATION => {
            let mut parsed =
                serde_json::from_str::<AutomationSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_automation(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_AUTOMATION_SECRETS => {
            serde_json::from_str::<AutomationSecrets>(json_text).map_err(parse_err)?;
            Ok(None)
        }
        CONFIG_KEY_METADATA => {
            let mut parsed =
                serde_json::from_str::<MetadataSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_metadata_settings(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_METADATA_SECRETS => {
            serde_json::from_str::<MetadataSecrets>(json_text).map_err(parse_err)?;
            Ok(None)
        }
        CONFIG_KEY_EMAIL => {
            let mut parsed = serde_json::from_str::<EmailSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_email_settings(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_EMAIL_SECRETS => {
            serde_json::from_str::<EmailSecrets>(json_text).map_err(parse_err)?;
            Ok(None)
        }
        CONFIG_KEY_MOBILE => {
            let mut parsed =
                serde_json::from_str::<MobileSettings>(json_text).map_err(parse_err)?;
            validate_and_normalize_mobile_settings(&mut parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_MEDIA_MANAGEMENT => {
            let parsed =
                serde_json::from_str::<MediaManagementConfig>(json_text).map_err(parse_err)?;
            validate_media_management_backup(&parsed)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        CONFIG_KEY_HYGIENE_POLICY => {
            let parsed = serde_json::from_str::<HygienePolicy>(json_text).map_err(parse_err)?;
            if parsed.blocked_extensions.len() > MAX_EXTENSIONS {
                return Err(CoreError::validation(
                    format!(
                        "hygiene_policy.blocked_extensions cannot exceed {MAX_EXTENSIONS} entries"
                    ),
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
            Ok(None)
        }
        CONFIG_KEY_VERSIONS_SETTINGS => {
            let parsed = serde_json::from_str::<VersionsSettings>(json_text).map_err(parse_err)?;
            Ok(Some(serde_json::to_string(&parsed).map_err(ser_err)?))
        }
        KEY_PROWLARR_CONFIG => {
            let mut parsed =
                serde_json::from_str::<ProwlarrConfigBackup>(json_text).map_err(parse_err)?;
            let trimmed_url = parsed.base_url.trim().trim_end_matches('/').to_string();
            if !trimmed_url.is_empty() {
                if trimmed_url.chars().count() > 512 {
                    return Err(CoreError::validation(
                        "prowlarr.config.base_url exceeds 512 characters",
                        Some("content"),
                    ));
                }
                validate_backup_clean_url(&trimmed_url, "prowlarr.config.base_url")?;
            }
            parsed.base_url = trimmed_url;
            if parsed.tag_filter.chars().any(char::is_control)
                || parsed.tag_filter.chars().count() > 255
            {
                return Err(CoreError::validation(
                    "prowlarr.config.tag_filter is invalid",
                    Some("content"),
                ));
            }
            if parsed.synced_indexer_ids.len() > 2_000 {
                return Err(CoreError::validation(
                    "prowlarr.config synced_indexer_ids cannot exceed 2000 entries",
                    Some("content"),
                ));
            }
            let normalized = serde_json::to_string(&parsed).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!(
                    "Failed re-serializing prowlarr.config backup: {e}"
                ))
            })?;
            Ok(Some(normalized))
        }
        KEY_PROWLARR_API_KEY => {
            if json_text.chars().any(char::is_control) || json_text.len() > 512 {
                return Err(CoreError::validation(
                    "prowlarr.api_key in backup is invalid",
                    Some("content"),
                ));
            }
            Ok(None)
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
            Ok(None)
        }
        KEY_PLEX_CLIENT_ID => {
            if json_text.chars().any(char::is_control) || json_text.len() > 128 {
                return Err(CoreError::validation(
                    "auth.plex_client_id in backup is invalid",
                    Some("content"),
                ));
            }
            Ok(None)
        }
        crate::config_store::SYSTEM_INSTANCE_ID_SETTING_KEY => {
            let parsed = uuid::Uuid::parse_str(json_text.trim()).map_err(|_| {
                CoreError::validation(
                    "system.instance_id in backup must be a valid UUID",
                    Some("content"),
                )
            })?;
            if parsed.is_nil() {
                return Err(CoreError::validation(
                    "system.instance_id in backup must not be the nil UUID",
                    Some("content"),
                ));
            }
            Ok(Some(parsed.to_string()))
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
            Ok(None)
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
            Ok(None)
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
            Ok(None)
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
            Ok(None)
        }
        CONFIG_KEY_QUALITY_GITHUB_TOKEN => {
            if json_text.chars().any(char::is_control) || json_text.len() > 512 {
                return Err(CoreError::validation(
                    "settings.quality.github_token in backup is invalid",
                    Some("content"),
                ));
            }
            Ok(None)
        }
        KEY_BUILTIN_QUALITY_SEEDED
        | KEY_ANIME_QUALITY_SEEDED
        | KEY_SIMPLE_STAGE_GROUPS_BACKFILLED
        | KEY_SIMPLE_DEFAULT_LABELS_BACKFILLED
        | KEY_SERIES_ROLLUPS_V2_BACKFILLED
        | KEY_PERSONAL_LISTS_PERM_BACKFILLED => {
            if !matches!(json_text.trim(), "true" | "false" | "1" | "0") {
                return Err(CoreError::validation(
                    format!("Backup seed flag '{key}' has invalid value"),
                    Some("content"),
                ));
            }
            Ok(None)
        }
        _ => Err(CoreError::validation(
            format!("Backup contains unsupported setting key '{key}'"),
            Some("content"),
        )),
    }
}
