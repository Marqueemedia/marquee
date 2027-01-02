//! Root-confined `O(1)` SQL path-to-target resolver for external transcoder rescans.
//!
//! Owns `ResolvedPathRescanTargets` and `ScannerService::resolve_path_for_rescan`, mapping a
//! host/container file or folder path (including swapped standalone video extensions) to its
//! owning `version_targets` row(s). Does *not* mutate DB rows or invoke `ffprobe`.
//! Invariants: all filesystem checks run inside `spawn_blocking`, symlink escapes and recycle-bin
//! paths return validation errors, and paths outside configured root folders return `Forbidden`.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use marquee_db::entities::{media_files, root_folders, version_targets};
use marquee_domain::parser::is_video_file;
use marquee_domain::{LibraryId, MediaItemId, RootFolderId, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::error::CoreError;
use crate::media_fs::{
    ensure_within_root, is_forbidden_system_path_async, is_within_recycle_bin,
    lexical_normalize_abs, load_media_management_config, normalize_rel_path,
};

use super::ScannerService;
use super::stem_swap::{normalize_stem_ignoring_codecs, split_parent_and_stem};

const MAX_PATH_PREFIX_SEGMENTS: usize = 32;
const ALT_VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "ts", "m2ts", "wmv", "webm", "mpg", "mpeg", "flv", "ogm",
    "divx",
];

/// Version target(s) resolved from an external filesystem path for `POST /api/v1/files/rescan`.
#[derive(Debug, Clone)]
pub struct ResolvedPathRescanTargets {
    pub root_folder_id: RootFolderId,
    pub primary_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub additional_target_ids: Vec<VersionTargetId>,
}

impl ResolvedPathRescanTargets {
    /// Returns the primary target ID followed by any shared-folder sibling target IDs.
    pub fn all_target_ids(&self) -> Vec<VersionTargetId> {
        let mut out = Vec::with_capacity(1 + self.additional_target_ids.len());
        out.push(self.primary_target_id);
        out.extend(self.additional_target_ids.iter().copied());
        out
    }
}

fn validate_rescan_path_lexical(raw_path: &str) -> Result<PathBuf, CoreError> {
    let trimmed = raw_path.trim();
    let len = trimmed.chars().count();
    if len == 0 || len > 4096 {
        return Err(CoreError::validation(
            "path must be between 1 and 4096 characters",
            Some("path"),
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "path must not contain control characters",
            Some("path"),
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(CoreError::validation(
            "path must not contain '..' traversal segments",
            Some("path"),
        ));
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err(CoreError::validation(
            "path must be an absolute path inside a configured library root folder",
            Some("path"),
        ));
    }
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "path must not contain '..' traversal segments",
            Some("path"),
        ));
    }
    let norm = lexical_normalize_abs(&candidate);
    if norm.parent().is_none() {
        return Err(CoreError::validation(
            "path cannot be the filesystem root",
            Some("path"),
        ));
    }
    Ok(candidate)
}

fn build_path_prefixes(rel_from_root: &str) -> Vec<String> {
    let mut prefixes = Vec::new();
    let mut current = String::new();
    for seg in rel_from_root
        .split('/')
        .filter(|s| !s.is_empty())
        .take(MAX_PATH_PREFIX_SEGMENTS)
    {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(seg);
        prefixes.push(current.clone());
    }
    prefixes
}

fn build_alt_extension_paths(rel_from_root: &str) -> Vec<String> {
    let (parent, stem_raw, ext_lower) = {
        let p = Path::new(rel_from_root);
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let (parent, file_name) = match rel_from_root.rsplit_once('/') {
            Some((par, name)) => (Some(par), name),
            None => (None, rel_from_root),
        };
        let stem = Path::new(file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(file_name);
        (parent, stem, ext)
    };
    if stem_raw.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(ALT_VIDEO_EXTENSIONS.len());
    for alt in ALT_VIDEO_EXTENSIONS {
        if *alt == ext_lower {
            continue;
        }
        let candidate = match parent {
            Some(par) => format!("{par}/{stem_raw}.{alt}"),
            None => format!("{stem_raw}.{alt}"),
        };
        if candidate.chars().count() <= 512 {
            out.push(candidate);
        }
    }
    out
}

fn unique_target_id(iter: impl Iterator<Item = i64>) -> Option<i64> {
    let set: HashSet<i64> = iter.collect();
    if set.len() == 1 {
        set.into_iter().next()
    } else {
        None
    }
}

impl ScannerService {
    /// Resolves an absolute filesystem path inside a configured library root folder to its owning
    /// `version_targets` row(s) using `O(1)` indexed SQL prefix lookups.
    pub async fn resolve_path_for_rescan(
        &self,
        raw_path: &str,
    ) -> Result<ResolvedPathRescanTargets, CoreError> {
        let candidate = validate_rescan_path_lexical(raw_path)?;
        if is_forbidden_system_path_async(candidate.clone()).await? {
            return Err(CoreError::validation(
                "path points to a protected system directory",
                Some("path"),
            ));
        }

        let roots = root_folders::Entity::find()
            .order_by_asc(root_folders::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let mm_cfg = load_media_management_config(&self.config_store).await?;
        let recycle_bin = mm_cfg.recycle_bin_path.map(PathBuf::from);

        let (root_folder_id, rel_from_root) = tokio::task::spawn_blocking(move || {
            let mut best_match: Option<(usize, i64, PathBuf, PathBuf)> = None;
            let mut first_symlink_err: Option<String> = None;

            for rf in roots {
                let rf_path = Path::new(&rf.path);
                match ensure_within_root(rf_path, &candidate) {
                    Ok(safe_canon) => {
                        let Ok(rf_canon) = std::fs::canonicalize(rf_path) else {
                            continue;
                        };
                        let Ok(rel) = safe_canon.strip_prefix(&rf_canon).map(Path::to_path_buf)
                        else {
                            continue;
                        };
                        let rf_len = rf_canon.as_os_str().len();
                        if best_match
                            .as_ref()
                            .is_none_or(|(best_len, _, _, _)| rf_len > *best_len)
                        {
                            best_match = Some((rf_len, rf.id, safe_canon, rel));
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if first_symlink_err.is_none()
                            && (msg.contains("Symlink") || msg.contains("traverses a symlink"))
                        {
                            first_symlink_err = Some(msg);
                        }
                    }
                }
            }

            let Some((_len, rf_id, safe_canon, rel)) = best_match else {
                if let Some(symlink_msg) = first_symlink_err {
                    return Err(CoreError::validation(symlink_msg, Some("path")));
                }
                return Err(CoreError::Forbidden(
                    "Path must lie within a configured library root folder".to_string(),
                ));
            };

            if is_within_recycle_bin(&safe_canon, recycle_bin.as_deref()) {
                return Err(CoreError::validation(
                    "Path lies within the recycle bin",
                    Some("path"),
                ));
            }
            if rel.as_os_str().is_empty() {
                return Err(CoreError::validation(
                    "Path must point to a media file or target folder inside a library root folder",
                    Some("path"),
                ));
            }
            let rel_norm = normalize_rel_path(&rel)?;
            Ok((rf_id, rel_norm))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Path confinement check panicked: {e}")))??;

        let conn = self.db.read().conn();
        let prefixes = build_path_prefixes(&rel_from_root);
        let mut matches = if prefixes.is_empty() {
            Vec::new()
        } else {
            version_targets::Entity::find()
                .filter(version_targets::Column::RootFolderId.eq(root_folder_id))
                .filter(version_targets::Column::FolderPath.is_in(prefixes))
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?
        };

        // Standalone-file stem-swap fallback (e.g. `Movie (2024).mp4` -> `Movie (2024).mkv`).
        if matches.is_empty() && is_video_file(Path::new(&rel_from_root)) {
            let alt_paths = build_alt_extension_paths(&rel_from_root);
            if !alt_paths.is_empty() {
                let alt_matches = version_targets::Entity::find()
                    .filter(version_targets::Column::RootFolderId.eq(root_folder_id))
                    .filter(version_targets::Column::FolderPath.is_in(alt_paths))
                    .order_by_asc(version_targets::Column::Id)
                    .all(conn)
                    .await?;
                if alt_matches.len() == 1 {
                    matches = alt_matches;
                }
            }
        }

        if matches.is_empty() {
            return Err(CoreError::NotFound(
                "No tracked version target found for path".to_string(),
            ));
        }

        let max_len = matches
            .iter()
            .map(|t| t.folder_path.len())
            .max()
            .unwrap_or(0);
        let mut candidates: Vec<version_targets::Model> = matches
            .into_iter()
            .filter(|t| t.folder_path.len() == max_len)
            .collect();

        // Shared-folder disambiguation when multiple version targets share `(root_folder_id, folder_path)`.
        if candidates.len() > 1
            && let Some(folder_path) = candidates.first().map(|t| t.folder_path.clone())
            && let Some(file_rel) = rel_from_root
                .strip_prefix(&folder_path)
                .and_then(|rest| rest.strip_prefix('/'))
                .filter(|rest| !rest.is_empty())
        {
            let candidate_ids: Vec<i64> = candidates.iter().map(|t| t.id).collect();
            let files = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(candidate_ids))
                .all(conn)
                .await?;

            let req_stem = split_parent_and_stem(file_rel);
            let req_norm = (
                req_stem.0.clone(),
                normalize_stem_ignoring_codecs(&req_stem.1),
            );

            let narrowed = unique_target_id(
                files
                    .iter()
                    .filter(|f| f.relative_path == file_rel)
                    .map(|f| f.version_target_id),
            )
            .or_else(|| {
                unique_target_id(
                    files
                        .iter()
                        .filter(|f| split_parent_and_stem(&f.relative_path) == req_stem)
                        .map(|f| f.version_target_id),
                )
            })
            .or_else(|| {
                if req_norm.1.len() < 3 {
                    return None;
                }
                unique_target_id(
                    files
                        .iter()
                        .filter(|f| {
                            let (p, s) = split_parent_and_stem(&f.relative_path);
                            (p, normalize_stem_ignoring_codecs(&s)) == req_norm
                        })
                        .map(|f| f.version_target_id),
                )
            });

            if let Some(winner_id) = narrowed {
                candidates.retain(|t| t.id == winner_id);
            }
        }

        let primary = candidates.remove(0);
        let additional_target_ids = candidates
            .into_iter()
            .map(|t| VersionTargetId::new(t.id))
            .collect();

        Ok(ResolvedPathRescanTargets {
            root_folder_id: RootFolderId::new(root_folder_id),
            primary_target_id: VersionTargetId::new(primary.id),
            media_item_id: MediaItemId::new(primary.media_item_id),
            library_id: LibraryId::new(primary.library_id),
            additional_target_ids,
        })
    }
}
