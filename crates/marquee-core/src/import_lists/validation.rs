//! Import list validation, anti-exfiltration credential guards, and live-DB RBAC enforcement.
//!
//! Owns [`import_list_secret_aad`], field/secret/OAuth-handle/tag validators,
//! `ensure_saved_secret_reuse_safe`, and `validate_import_list_actor_and_target_tx`.
//! Does *not* own DB CRUD (`service.rs`) or sync orchestration (`sync/`).
//! Invariants: blocks saved-secret replay across origin/downgrade/mode changes and enforces
//! live-DB `system.settings`, `library.manage`/`library.delete`/`queue.manage`, and delegation checks.

use std::collections::BTreeSet;

use marquee_db::entities::{import_lists, libraries, quality_profiles, root_folders};
use marquee_domain::{
    ImportListAction, ImportListProviderType, ImportListSyncLevel, LibraryId, QualityProfileId,
    RootFolderId, TagId, UserId,
};
use marquee_integrations::http::{redact_secrets_in_text, same_url_origin};
use marquee_integrations::lists::http_fetch::scrub_secret_text;
use marquee_integrations::lists::{
    CustomJsonImportConfig, CustomRssImportConfig, PlexImportConfig, PlexImportMode,
    import_list_capabilities, validate_custom_auth_header_value, validate_plex_rss_url,
    validate_provider_config as validate_integration_provider_config,
};
use sea_orm::{DatabaseTransaction, EntityTrait};
use secrecy::SecretString;
use serde_json::Value;

use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::{IamService, resolve_actor_context_tx};
use crate::requests::RequestUserPrivilegeGuard;

const MAX_OAUTH_OR_API_KEY_SECRET_BYTES: usize = 8192;
pub(super) const MAX_SYNC_INTERVAL_MINUTES: i32 = 43_200; // 30 days
pub(super) const MIN_YEAR_BOUND: i32 = 1870;
pub(super) const MAX_YEAR_BOUND: i32 = 2100;
pub(super) const MAX_IMPORT_LIST_TAGS: usize = 100;
const MAX_OAUTH_HANDLE_LEN: usize = 128;

/// Canonical AEAD associated data string for `import_lists.secret_enc`.
pub fn import_list_secret_aad(list_id: i64) -> String {
    format!("import_list:{list_id}:secret")
}

/// Validates an opaque OAuth capability handle (`poll_id` or `grant_id`).
pub(super) fn validate_oauth_handle(raw: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_OAUTH_HANDLE_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            format!("{field} must be 1–{MAX_OAUTH_HANDLE_LEN} printable characters"),
            Some(field),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validates and deduplicates `tag_ids`, rejecting payloads above `MAX_IMPORT_LIST_TAGS`.
pub(super) fn validate_tag_ids(tag_ids: &[TagId]) -> Result<Vec<i64>, CoreError> {
    if tag_ids.len() > MAX_IMPORT_LIST_TAGS {
        return Err(CoreError::validation(
            format!("tag_ids cannot contain more than {MAX_IMPORT_LIST_TAGS} entries"),
            Some("tag_ids"),
        ));
    }
    let uniq: BTreeSet<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    Ok(uniq.into_iter().collect())
}

pub(super) fn scrub_secret_message(raw: &str, secret: Option<&str>) -> String {
    let sec = secret
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| SecretString::from(s.to_string()));
    scrub_secret_text(raw, sec.as_ref())
}

pub(super) fn validate_provider_config(
    provider: ImportListProviderType,
    config: &Value,
) -> Result<(), CoreError> {
    validate_integration_provider_config(provider, config)
        .map_err(|e| CoreError::validation(e.to_string(), Some("config")))
}

pub(super) fn validate_provider_secret(
    provider: ImportListProviderType,
    config: &Value,
    secret_plain: &str,
) -> Result<(), CoreError> {
    let trimmed = secret_plain.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if !import_list_capabilities(provider).supports_secret_override {
        return Err(CoreError::validation(
            format!("Provider '{}' does not accept a secret override", provider.as_str()),
            Some("secret_override"),
        ));
    }
    match provider {
        ImportListProviderType::Plex => {
            let parsed: PlexImportConfig = serde_json::from_value(config.clone()).map_err(|e| {
                CoreError::validation(format!("Invalid Plex config: {e}"), Some("config"))
            })?;
            match parsed.mode {
                PlexImportMode::Rss => {
                    validate_plex_rss_url(trimmed).map_err(|e| {
                        CoreError::validation(
                            redact_secrets_in_text(&e.to_string()),
                            Some("secret_override"),
                        )
                    })?;
                }
                PlexImportMode::Token => {
                    validate_custom_auth_header_value(secret_plain).map_err(|_| {
                        CoreError::validation(
                            "Plex token contains invalid HTTP header characters or exceeds maximum length",
                            Some("secret_override"),
                        )
                    })?;
                }
            }
        }
        ImportListProviderType::CustomJson | ImportListProviderType::CustomRss => {
            validate_custom_auth_header_value(secret_plain)
                .map_err(|e| CoreError::validation(e.to_string(), Some("secret_override")))?;
        }
        ImportListProviderType::MdbList
        | ImportListProviderType::Trakt
        | ImportListProviderType::Tmdb
        | ImportListProviderType::Simkl
        | ImportListProviderType::AniList
        | ImportListProviderType::MyAnimeList => {
            if secret_plain.len() > MAX_OAUTH_OR_API_KEY_SECRET_BYTES
                || secret_plain.chars().any(char::is_control)
            {
                return Err(CoreError::validation(
                    "Secret override contains invalid control characters or exceeds maximum length",
                    Some("secret_override"),
                ));
            }
        }
        ImportListProviderType::Letterboxd => {
            return Err(CoreError::validation(
                format!("Provider '{}' does not accept a secret override", provider.as_str()),
                Some("secret_override"),
            ));
        }
    }
    Ok(())
}

/// Anti-exfiltration credential guard: prevents a saved encrypted secret from being silently
/// replayed against a different provider, a different feed URL origin, an HTTPS→HTTP downgrade,
/// an altered `auth_header_name`, or a switched Plex mode (`token` ↔ `rss`).
pub(super) fn ensure_saved_secret_reuse_safe(
    requested_provider: ImportListProviderType,
    saved_row: &import_lists::Model,
    requested_config: &Value,
) -> Result<(), CoreError> {
    if saved_row.provider != requested_provider.as_str() {
        return Err(CoreError::validation(
            "Saved import list belongs to a different provider; provide a fresh secret or clear saved_list_id",
            Some("saved_list_id"),
        ));
    }

    let has_saved_secret = saved_row
        .secret_enc
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    if !has_saved_secret {
        return Ok(());
    }

    let saved_config: Value = serde_json::from_str(&saved_row.config_json).map_err(|_| {
        CoreError::validation(
            "Saved import list configuration could not be verified for secret reuse; provide a fresh secret or clear it",
            Some("config"),
        )
    })?;

    match requested_provider {
        ImportListProviderType::CustomJson => {
            let old_cfg = serde_json::from_value::<CustomJsonImportConfig>(saved_config).map_err(
                |_| {
                    CoreError::validation(
                        "Saved Custom JSON config could not be verified; provide a fresh secret or clear it",
                        Some("config"),
                    )
                },
            )?;
            let new_cfg =
                serde_json::from_value::<CustomJsonImportConfig>(requested_config.clone())
                    .map_err(|e| CoreError::validation(format!("Invalid Custom JSON config: {e}"), Some("config")))?;
            if !same_url_origin(&old_cfg.url, &new_cfg.url)
                || !old_cfg
                    .resolved_auth_header_name()
                    .eq_ignore_ascii_case(new_cfg.resolved_auth_header_name())
            {
                return Err(CoreError::validation(
                    "Cannot reuse a saved secret after changing the feed URL origin, downgrading HTTPS to HTTP, or changing auth_header_name; provide a fresh secret or clear the saved secret",
                    Some("config"),
                ));
            }
        }
        ImportListProviderType::CustomRss => {
            let old_cfg = serde_json::from_value::<CustomRssImportConfig>(saved_config).map_err(
                |_| {
                    CoreError::validation(
                        "Saved Custom RSS config could not be verified; provide a fresh secret or clear it",
                        Some("config"),
                    )
                },
            )?;
            let new_cfg =
                serde_json::from_value::<CustomRssImportConfig>(requested_config.clone())
                    .map_err(|e| CoreError::validation(format!("Invalid Custom RSS config: {e}"), Some("config")))?;
            if !same_url_origin(&old_cfg.url, &new_cfg.url)
                || !old_cfg
                    .resolved_auth_header_name()
                    .eq_ignore_ascii_case(new_cfg.resolved_auth_header_name())
            {
                return Err(CoreError::validation(
                    "Cannot reuse a saved secret after changing the feed URL origin, downgrading HTTPS to HTTP, or changing auth_header_name; provide a fresh secret or clear the saved secret",
                    Some("config"),
                ));
            }
        }
        ImportListProviderType::Plex => {
            let old_mode = serde_json::from_value::<PlexImportConfig>(saved_config)
                .ok()
                .map(|c| c.mode);
            let new_mode = serde_json::from_value::<PlexImportConfig>(requested_config.clone())
                .ok()
                .map(|c| c.mode);
            if !matches!((old_mode, new_mode), (Some(a), Some(b)) if a == b) {
                return Err(CoreError::validation(
                    "Cannot reuse a saved Plex secret after switching between Token and RSS mode; provide a fresh secret or clear the saved secret",
                    Some("config"),
                ));
            }
        }
        ImportListProviderType::MdbList
        | ImportListProviderType::Trakt
        | ImportListProviderType::Tmdb
        | ImportListProviderType::Simkl
        | ImportListProviderType::AniList
        | ImportListProviderType::MyAnimeList
        | ImportListProviderType::Letterboxd => {}
    }

    Ok(())
}

pub(super) fn validate_common_fields(
    name: &str,
    action: ImportListAction,
    max_items_per_sync: i32,
    sync_interval_minutes: i32,
    min_rating: Option<f64>,
    min_year: Option<i32>,
    request_user_id: Option<UserId>,
) -> Result<String, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Import list name must be between 1 and 128 printable characters",
            Some("name"),
        ));
    }
    if !(1..=500).contains(&max_items_per_sync) {
        return Err(CoreError::validation(
            "max_items_per_sync must be between 1 and 500",
            Some("max_items_per_sync"),
        ));
    }
    if !(60..=MAX_SYNC_INTERVAL_MINUTES).contains(&sync_interval_minutes) {
        return Err(CoreError::validation(
            format!("sync_interval_minutes must be between 60 and {MAX_SYNC_INTERVAL_MINUTES}"),
            Some("sync_interval_minutes"),
        ));
    }
    if let Some(rating) = min_rating
        && (!rating.is_finite() || !(0.0..=100.0).contains(&rating))
    {
        return Err(CoreError::validation(
            "min_rating must be a finite number between 0 and 100",
            Some("min_rating"),
        ));
    }
    if let Some(year) = min_year
        && !(MIN_YEAR_BOUND..=MAX_YEAR_BOUND).contains(&year)
    {
        return Err(CoreError::validation(
            format!("min_year must be between {MIN_YEAR_BOUND} and {MAX_YEAR_BOUND}"),
            Some("min_year"),
        ));
    }
    if action == ImportListAction::CreateRequest && request_user_id.is_none() {
        return Err(CoreError::validation(
            "request_user_id is required when action is create_request",
            Some("request_user_id"),
        ));
    }
    Ok(trimmed.to_string())
}

/// Validate import-list RBAC invariants inside `write_tx`:
/// - Acting principal (when present) must hold live `system.settings` (plus `library.manage`,
///   `library.delete` for `RemoveAndKeepFiles`, and `queue.manage` for `search_on_add` when
///   `action == AddToLibrary`, or `requests.create`/`requests.manage` for `CreateRequest`).
/// - Whenever `request_user_id` is set, delegates to Core
///   `IamService::validate_actor_delegates_to_user_tx`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn validate_import_list_actor_and_target_tx(
    tx: &DatabaseTransaction,
    config_store: &ConfigStore,
    actor_id: Option<UserId>,
    actor_perms_cap: Option<&std::collections::BTreeSet<String>>,
    actor_is_scoped_key: bool,
    action: ImportListAction,
    effective_sync_level: ImportListSyncLevel,
    search_on_add: bool,
    request_user_id: Option<UserId>,
) -> Result<(), CoreError> {
    let resolved_actor =
        resolve_actor_context_tx(tx, actor_id, actor_perms_cap, actor_is_scoped_key).await?;
    if let Some(ref actor) = resolved_actor {
        if !actor.permissions.contains("system.settings") {
            return Err(CoreError::Forbidden(
                "Managing import lists requires 'system.settings' permission".to_string(),
            ));
        }
        if action == ImportListAction::AddToLibrary {
            if !actor.permissions.contains("library.manage") {
                return Err(CoreError::Forbidden(
                    "Import lists that add items directly to a library require 'library.manage' permission"
                        .to_string(),
                ));
            }
            if effective_sync_level == ImportListSyncLevel::RemoveAndKeepFiles
                && !actor.permissions.contains("library.delete")
            {
                return Err(CoreError::Forbidden(
                    "Import lists with sync_level 'remove_and_keep_files' require 'library.delete' permission"
                        .to_string(),
                ));
            }
            if search_on_add && !actor.permissions.contains("queue.manage") {
                return Err(CoreError::Forbidden(
                    "Enabling search_on_add on an import list requires 'queue.manage' permission"
                        .to_string(),
                ));
            }
        }
        if action == ImportListAction::CreateRequest
            && !actor.permissions.contains("requests.create")
            && !actor.permissions.contains("requests.manage")
        {
            return Err(CoreError::Forbidden(
                "Import lists that submit media requests require 'requests.create' or 'requests.manage' permission"
                    .to_string(),
            ));
        }
    }

    if let Some(target_uid) = request_user_id {
        let target_required: &[&str] = if action == ImportListAction::CreateRequest {
            &["requests.create", "requests.manage"]
        } else {
            &[]
        };
        let target_principal = IamService::validate_actor_delegates_to_user_tx(
            tx,
            actor_id,
            actor_perms_cap,
            actor_is_scoped_key,
            target_uid,
            target_required,
            "Configured request_user_id does not hold 'requests.create' or 'requests.manage' permission",
            &["system.users", "requests.manage"],
        )
        .await?;
        if let Some(ref actor) = resolved_actor
            && let Some(ref live_principal) = actor.principal
        {
            RequestUserPrivilegeGuard::new(config_store.clone())
                .ensure_actor_can_manage_target_user_tx(tx, live_principal, &target_principal)
                .await?;
        }
    }

    Ok(())
}

/// Validates optional `target_library_id`, `quality_profile_id`, and `root_folder_id` foreign keys
/// (including verifying `root_folder.library_id == target_library_id` when both are provided) so
/// invalid or cross-library IDs return `400` instead of raw DB foreign-key `500` errors.
pub(super) async fn validate_import_list_target_fks_tx(
    tx: &DatabaseTransaction,
    target_library_id: Option<LibraryId>,
    quality_profile_id: Option<QualityProfileId>,
    root_folder_id: Option<RootFolderId>,
) -> Result<(), CoreError> {
    if let Some(lid) = target_library_id
        && libraries::Entity::find_by_id(lid.as_i64())
            .one(tx)
            .await?
            .is_none()
    {
        return Err(CoreError::validation(
            format!("Target library {} not found", lid.as_i64()),
            Some("target_library_id"),
        ));
    }
    if let Some(pid) = quality_profile_id
        && quality_profiles::Entity::find_by_id(pid.as_i64())
            .one(tx)
            .await?
            .is_none()
    {
        return Err(CoreError::validation(
            format!("Quality profile {} not found", pid.as_i64()),
            Some("quality_profile_id"),
        ));
    }
    if let Some(rfid) = root_folder_id {
        let Some(rf) = root_folders::Entity::find_by_id(rfid.as_i64())
            .one(tx)
            .await?
        else {
            return Err(CoreError::validation(
                format!("Root folder {} not found", rfid.as_i64()),
                Some("root_folder_id"),
            ));
        };
        if let Some(lid) = target_library_id
            && rf.library_id != lid.as_i64()
        {
            return Err(CoreError::validation(
                format!(
                    "Root folder {} does not belong to target library {}",
                    rfid.as_i64(),
                    lid.as_i64()
                ),
                Some("root_folder_id"),
            ));
        }
    }
    Ok(())
}
