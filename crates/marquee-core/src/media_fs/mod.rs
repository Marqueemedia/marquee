//! Shared media filesystem utilities, media-management config, and hygiene policy persistence.
//!
//! Owns `CONFIG_KEY_MEDIA_MANAGEMENT` / `CONFIG_KEY_HYGIENE_POLICY` load/save helpers,
//! `MARQUEE_READ_ONLY` safe-mode detection, `hash_dedup_key`, and re-exports from `paths`,
//! `transfer`, and `metadata`. Does *not* own DB catalog rows (`importer/`, `scanner/`).
//! Invariants: validates octal chmod modes and recycle-bin path safety before persisting config.

use std::path::Path;

use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;
use sha2::{Digest, Sha256};

use crate::config_store::ConfigStore;
use crate::error::CoreError;

mod metadata;
mod os_primitives;
mod paths;
mod permissions;
mod recycle_bin;
mod transfer;

pub const CONFIG_KEY_MEDIA_MANAGEMENT: &str = "media_management";
pub const CONFIG_KEY_HYGIENE_POLICY: &str = "hygiene_policy";
pub use crate::outbox::{
    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
};

pub use metadata::{
    ExistingFileProvenance, ExtractedFileMetadata, FileScoreExtra, extract_file_metadata,
    extract_file_metadata_with_context, extract_file_metadata_with_extra,
};
pub use paths::{
    DiskUsage, canonicalize_best_effort, check_minimum_free_space,
    ensure_recycle_bin_disjoint_from_root, ensure_recycle_bin_disjoint_from_root_async,
    ensure_within_root, is_forbidden_system_path, is_forbidden_system_path_async,
    is_ignored_dir_name, is_ignored_extra_subdir_name, is_ignored_system_dir_name,
    is_ignored_video_extra_filename, is_probable_sample_filename, is_same_or_ancestor_path,
    is_within_data_dir, is_within_recycle_bin, lexical_normalize_abs, normalize_rel_path,
    overlaps_data_dir, probe_disk_usage, reject_ancestor_symlinks,
    reject_ancestor_symlinks_for_field, resolve_target_base_dir, resolve_target_base_dir_async,
    resolve_target_dir, resolve_target_dir_async, validate_non_root_non_system_path,
    validate_recycle_bin_path, validate_recycle_bin_path_async,
    validate_recycle_bin_path_async_with_data_dir, validate_recycle_bin_path_with_data_dir,
};
pub(crate) use os_primitives::{rename_noreplace_with_retry, rename_with_retry};
pub use os_primitives::{open_regular_file_nofollow, rename_noreplace, sync_parent_dir};
pub use recycle_bin::{
    RecycleBinCleanupSummary, cleanup_expired_recycle_bin,
    cleanup_expired_recycle_bin_with_cancel, cleanup_expired_recycle_bin_with_data_dir,
    move_to_recycle_bin, move_to_recycle_bin_as, prune_empty_dirs_up_to,
};
pub(crate) use permissions::{
    apply_file_permissions, apply_group_ownership, create_dir_all_with_perms,
    create_dir_all_with_perms_and_group, parse_safe_unix_mode, resolve_chown_group,
};
#[cfg(unix)]
pub(crate) use permissions::resolve_unix_gid;
pub use transfer::{
    TransferMode, TransferOutcome, atomic_move_noreplace_with_group_fallback,
    atomic_move_noreplace_with_group_fallback_cancel, atomic_transfer_file,
    atomic_transfer_file_with_fallback, atomic_transfer_file_with_group_fallback,
    is_case_only_same_file,
};

#[cfg(not(unix))]
pub(crate) fn resolve_unix_gid(_raw: &str) -> Option<u32> {
    None
}

pub(crate) fn is_valid_safe_unix_mode(raw: &str) -> bool {
    parse_safe_unix_mode(raw).is_some()
}

pub(crate) fn is_valid_chown_group(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 64
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Build a fixed-length outbox `dedup_key` (always well below `VARCHAR(255)`).
pub fn hash_dedup_key(prefix: &str, value: &str) -> String {
    let digest = hex::encode(Sha256::digest(value.as_bytes()));
    format!("{prefix}:{digest}")
}

/// Returns `true` when `MARQUEE_READ_ONLY` is set in the process environment,
/// hard-locking Read-Only Safe Mode on across all services.
pub fn is_read_only_env_locked() -> bool {
    std::env::var("MARQUEE_READ_ONLY")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub async fn load_media_management_config(
    config_store: &ConfigStore,
) -> Result<MediaManagementConfig, CoreError> {
    let mut cfg = match config_store
        .get_json::<MediaManagementConfig>(CONFIG_KEY_MEDIA_MANAGEMENT)
        .await?
    {
        Some((_, v)) => v,
        None => MediaManagementConfig::default(),
    };
    cfg.normalize();
    if is_read_only_env_locked() {
        cfg.read_only_mode = true;
    }
    Ok(cfg)
}

pub async fn save_media_management_config(
    config_store: &ConfigStore,
    cfg: MediaManagementConfig,
) -> Result<MediaManagementConfig, CoreError> {
    save_media_management_config_with_data_dir(config_store, cfg, None).await
}

pub async fn save_media_management_config_with_data_dir(
    config_store: &ConfigStore,
    mut cfg: MediaManagementConfig,
    data_dir: Option<&Path>,
) -> Result<MediaManagementConfig, CoreError> {
    if cfg.set_permissions {
        if parse_safe_unix_mode(&cfg.chmod_folder).is_none() {
            return Err(CoreError::validation(
                "Folder permissions (chmod) must be a valid 3- or 4-digit octal mode (e.g. 755 or 0755)",
                Some("chmod_folder"),
            ));
        }
        if parse_safe_unix_mode(&cfg.chmod_file).is_none() {
            return Err(CoreError::validation(
                "File permissions (chmod) must be a valid 3- or 4-digit octal mode (e.g. 644 or 0644)",
                Some("chmod_file"),
            ));
        }
    }
    if let Some(ref grp) = cfg.chown_group
        && !grp.trim().is_empty()
        && !is_valid_chown_group(grp)
    {
        return Err(CoreError::validation(
            "Group ownership (chown_group) must be a valid numeric GID or group name (1-64 characters)",
            Some("chown_group"),
        ));
    }
    cfg.normalize();
    if is_read_only_env_locked() {
        cfg.read_only_mode = true;
    }
    if let Some(ref bin) = cfg.recycle_bin_path {
        paths::validate_recycle_bin_path_async_with_data_dir(Path::new(bin), data_dir).await?;
    }
    config_store
        .set_json(CONFIG_KEY_MEDIA_MANAGEMENT, &cfg, 1)
        .await?;
    Ok(cfg)
}

pub async fn load_hygiene_policy(config_store: &ConfigStore) -> Result<HygienePolicy, CoreError> {
    let policy = match config_store
        .get_json::<HygienePolicy>(CONFIG_KEY_HYGIENE_POLICY)
        .await?
    {
        Some((_, v)) => v,
        None => HygienePolicy::default(),
    };
    Ok(policy)
}

pub async fn save_hygiene_policy(
    config_store: &ConfigStore,
    mut policy: HygienePolicy,
) -> Result<HygienePolicy, CoreError> {
    policy.packed_archive_wait_mins = policy.packed_archive_wait_mins.clamp(0, 1_440);
    policy.blocked_filename_patterns = policy
        .blocked_filename_patterns
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .collect();
    policy.allowed_patterns = policy
        .allowed_patterns
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .collect();
    config_store
        .set_json(CONFIG_KEY_HYGIENE_POLICY, &policy, 1)
        .await?;
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_dedup_key_produces_fixed_length_prefixed_sha256() {
        let k = hash_dedup_key("refresh", "/media/movies/Some Very Long Path");
        assert!(k.starts_with("refresh:"));
        assert_eq!(k.len(), "refresh:".len() + 64);
    }

    #[tokio::test]
    async fn save_media_management_validates_chown_group_even_without_set_permissions() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let store = ConfigStore::new(db, std::sync::Arc::new(crate::crypto::SecretKey::ephemeral_for_tests()));
        let cfg = MediaManagementConfig {
            set_permissions: false,
            chown_group: Some("bad group;rm -rf /".to_string()),
            ..MediaManagementConfig::default()
        };
        let err = save_media_management_config(&store, cfg).await.unwrap_err();
        assert!(matches!(err, CoreError::Validation { field: Some(f), .. } if f == "chown_group"));
    }
}
