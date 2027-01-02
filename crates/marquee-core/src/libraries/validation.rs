//! Validation, path normalization, overlap checks, and DB reference guards for libraries.
//!
//! Owns `validate_library_name`, `validate_scan_custom_label`, `validate_root_folder_path_async`,
//! `ensure_no_root_folder_overlap_async`, `ensure_quality_profile_exists`, and tag helpers.
//! Does *not* own write transactions (`crud`, `root_folders`) or virtual library validation.
//! Invariants: rejects control chars before trimming; runs filesystem syscalls via `spawn_blocking`.

use std::path::{Path, PathBuf};

use marquee_db::PgLockExt;
use marquee_db::entities::{library_default_tags, quality_profiles, tags};
use marquee_domain::{MediaType, QualityProfileId};
use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};

use super::SQL_IN_CHUNK_SIZE;
use crate::config_store::ConfigStore;
use crate::error::CoreError;

pub(super) fn validate_library_name(raw: &str) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Library name must not contain control characters",
            Some("name"),
        ));
    }
    let clean = raw.trim();
    let chars = clean.chars().count();
    if chars == 0 || chars > 128 {
        return Err(CoreError::validation(
            "Library name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    Ok(clean.to_string())
}

pub(super) fn validate_scan_custom_label(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Custom version label must not contain control characters",
            Some("scan_custom_label"),
        ));
    }
    let clean = val.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    if clean.chars().count() > 64 {
        return Err(CoreError::validation(
            "Custom version label must be 64 characters or fewer",
            Some("scan_custom_label"),
        ));
    }
    Ok(Some(clean.to_string()))
}

pub(super) fn normalize_root_folder_lexical(raw: &str) -> String {
    let normalized = crate::media_fs::lexical_normalize_abs(Path::new(raw));
    let text = normalized.to_string_lossy();
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(super) fn paths_equal_or_nested(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(crate) fn check_root_folder_lexical_overlap_sync(
    candidate: &str,
    existing_paths: &[String],
    field: &str,
) -> Result<(), CoreError> {
    let cand_lex = crate::media_fs::lexical_normalize_abs(Path::new(candidate));
    for existing in existing_paths {
        let ex_lex = crate::media_fs::lexical_normalize_abs(Path::new(existing));
        if cand_lex == ex_lex {
            return Err(CoreError::Conflict(format!(
                "Root folder '{candidate}' duplicates existing root folder '{existing}'"
            )));
        }
        if paths_equal_or_nested(&cand_lex, &ex_lex) {
            return Err(CoreError::validation(
                format!("Root folder '{candidate}' overlaps existing root folder '{existing}'"),
                Some(field),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_root_folder_overlap_sync(
    candidate: &str,
    existing_paths: &[String],
    field: &str,
) -> Result<(), CoreError> {
    check_root_folder_lexical_overlap_sync(candidate, existing_paths, field)?;
    let cand_lex = crate::media_fs::lexical_normalize_abs(Path::new(candidate));
    let Some(cand_canon) = crate::media_fs::canonicalize_best_effort(&cand_lex) else {
        return Ok(());
    };

    for existing in existing_paths {
        let ex_lex = crate::media_fs::lexical_normalize_abs(Path::new(existing));
        if let Some(ec) = crate::media_fs::canonicalize_best_effort(&ex_lex)
            && paths_equal_or_nested(&cand_canon, &ec)
        {
            return Err(CoreError::validation(
                format!(
                    "Root folder '{candidate}' resolves to a path overlapping existing root folder '{existing}'"
                ),
                Some(field),
            ));
        }
    }
    Ok(())
}

pub(crate) async fn ensure_no_root_folder_overlap_async(
    candidate: &str,
    existing_paths: &[String],
    field: &str,
) -> Result<(), CoreError> {
    if existing_paths.is_empty() {
        return Ok(());
    }
    let cand = candidate.to_string();
    let existing = existing_paths.to_vec();
    let field_owned = field.to_string();
    tokio::task::spawn_blocking(move || {
        check_root_folder_overlap_sync(&cand, &existing, &field_owned)
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Root overlap check task failed: {e}")))?
}

pub(crate) async fn validate_root_folder_path_async(
    raw: &str,
    data_dir: Option<&Path>,
    field: &str,
) -> Result<String, CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Root folder path must not contain control characters",
            Some(field),
        ));
    }
    let clean = raw.trim().to_string();
    let chars = clean.chars().count();
    if chars == 0 || chars > 512 {
        return Err(CoreError::validation(
            "Root folder path must be between 1 and 512 characters",
            Some(field),
        ));
    }
    let data_dir_owned: Option<PathBuf> = data_dir.map(Path::to_path_buf);
    let field_owned = field.to_string();
    tokio::task::spawn_blocking(move || {
        let validated = crate::media_fs::validate_non_root_non_system_path(
            &clean,
            data_dir_owned.as_deref(),
            &field_owned,
        )?;
        Ok(normalize_root_folder_lexical(&validated))
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Root validation task failed: {e}")))?
}

pub(crate) async fn load_configured_recycle_bin_path(
    config_store: Option<&ConfigStore>,
) -> Result<Option<String>, CoreError> {
    let Some(store) = config_store else {
        return Ok(None);
    };
    let parsed = crate::media_fs::load_media_management_config(store).await?;
    Ok(parsed
        .recycle_bin_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()))
}

pub(super) async fn ensure_quality_profile_exists(
    tx: &sea_orm::DatabaseTransaction,
    profile_id: Option<QualityProfileId>,
    expected_media_type: MediaType,
    field: &str,
) -> Result<(), CoreError> {
    let Some(pid) = profile_id else {
        return Ok(());
    };
    let Some(profile) = quality_profiles::Entity::find_by_id(pid.as_i64())
        .lock_shared_pg(tx)
        .one(tx)
        .await?
    else {
        return Err(CoreError::validation(
            "Referenced quality profile does not exist",
            Some(field),
        ));
    };
    if profile.media_type != "any" && profile.media_type != expected_media_type.as_str() {
        return Err(CoreError::validation(
            format!(
                "Quality profile '{}' is for '{}' and cannot be assigned to a '{}' library",
                profile.name,
                profile.media_type,
                expected_media_type.as_str()
            ),
            Some(field),
        ));
    }
    Ok(())
}

pub(super) async fn ensure_tags_exist(
    tx: &sea_orm::DatabaseTransaction,
    tag_ids: &[i64],
) -> Result<(), CoreError> {
    let mut found = 0usize;
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let count = tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .count(tx)
            .await?;
        found = found.saturating_add(count as usize);
    }
    if found != tag_ids.len() {
        return Err(CoreError::validation(
            "One or more tag IDs do not exist",
            Some("default_tag_ids"),
        ));
    }
    Ok(())
}

pub(super) async fn insert_library_default_tags(
    tx: &sea_orm::DatabaseTransaction,
    library_id: i64,
    tag_ids: &[i64],
) -> Result<(), CoreError> {
    for chunk in tag_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let models: Vec<library_default_tags::ActiveModel> = chunk
            .iter()
            .map(|&tid| library_default_tags::ActiveModel {
                library_id: Set(library_id),
                tag_id: Set(tid),
            })
            .collect();
        library_default_tags::Entity::insert_many(models)
            .exec(tx)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validate_library_name_root_path_and_overlap_enforce_strict_invariants() {
        let cjk = "映画".repeat(64);
        assert!(validate_library_name(&cjk).is_ok());
        assert!(validate_library_name(&format!("{cjk}一")).is_err());
        assert!(validate_library_name("Bad\nLib").is_err());
        assert!(validate_library_name(" Bad").is_ok());
        assert!(validate_library_name("Bad\r").is_err());

        assert_eq!(
            validate_root_folder_path_async("/data/movies/", None, "path")
                .await
                .unwrap(),
            "/data/movies"
        );
        assert_eq!(
            validate_root_folder_path_async("/data//./movies/", None, "path")
                .await
                .unwrap(),
            "/data/movies"
        );
        assert!(
            validate_root_folder_path_async("/data/movies\n", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("/data/mov\nies", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("/data/../etc", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("relative/path", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("/", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("/etc", None, "path")
                .await
                .is_err()
        );
        assert!(
            validate_root_folder_path_async("/config/backups", Some(Path::new("/config")), "path")
                .await
                .is_err()
        );

        let existing = vec!["/media/movies".to_string()];
        assert!(matches!(
            check_root_folder_overlap_sync("/media/movies", &existing, "path"),
            Err(CoreError::Conflict(_))
        ));
        assert!(matches!(
            check_root_folder_overlap_sync("/media/movies/4k", &existing, "path"),
            Err(CoreError::Validation { .. })
        ));
        assert!(matches!(
            check_root_folder_overlap_sync("/media", &existing, "path"),
            Err(CoreError::Validation { .. })
        ));
        assert!(check_root_folder_overlap_sync("/media/tv", &existing, "path").is_ok());
    }
}
