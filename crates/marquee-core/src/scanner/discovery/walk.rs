//! Bounded, cancellable `jwalk` directory walks for target and unmatched library discovery.
//!
//! Owns `discover_video_files_in_dir`, `discover_unmatched_files`, `DiscoveryOutcome`, and
//! `UnmatchedDiscoveryOutcome`. Does *not* own candidate grouping (`discovery::grouping`) or
//! episode matching (`discovery::episode_match`).
//! Invariants: checks `ensure_within_root` before and after canonicalizing `target_dir`, caps
//! `walk_errors` at `MAX_DISCOVERY_WALK_ERRORS`, and honors `CancellationToken` inside loops.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use jwalk::WalkDir;
use marquee_domain::parser::{is_anime_extra_filename, is_video_file, parse_release_name};
use marquee_domain::{MediaType, RootFolderId};
use tokio_util::sync::CancellationToken;

use super::super::MAX_SCAN_DEPTH;
use super::super::types::{DiscoveredVideoFile, UnmatchedFile};
use crate::error::CoreError;
use crate::media_fs::{
    ensure_within_root, is_ignored_dir_name, is_ignored_system_dir_name,
    is_ignored_video_extra_filename, is_within_recycle_bin, normalize_rel_path,
};

pub(in crate::scanner) const MAX_DISCOVERY_WALK_ERRORS: usize = 50;

pub(in crate::scanner) struct DiscoveryOutcome {
    pub(in crate::scanner) files: Vec<DiscoveredVideoFile>,
    pub(in crate::scanner) walk_errors: Vec<String>,
}

pub(in crate::scanner) struct UnmatchedDiscoveryOutcome {
    pub(in crate::scanner) files: Vec<UnmatchedFile>,
    pub(in crate::scanner) hit_cap: bool,
    pub(in crate::scanner) walk_errors: Vec<String>,
}

fn push_walk_error(walk_errors: &mut Vec<String>, err: String) {
    if walk_errors.len() < MAX_DISCOVERY_WALK_ERRORS {
        walk_errors.push(err);
    }
}

pub(in crate::scanner) async fn discover_video_files_in_dir(
    root_path: PathBuf,
    target_dir: PathBuf,
    recycle_bin: Option<PathBuf>,
    cancel: &CancellationToken,
) -> Result<DiscoveryOutcome, CoreError> {
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let root_canon = std::fs::canonicalize(&root_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing root '{}': {e}",
                root_path.display()
            ))
        })?;
        ensure_within_root(&root_canon, &target_dir)?;
        let target_canon = std::fs::canonicalize(&target_dir).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing target dir '{}': {e}",
                target_dir.display()
            ))
        })?;
        if !target_canon.starts_with(&root_canon) {
            return Err(CoreError::validation(
                format!(
                    "Target directory '{}' escapes root folder '{}'",
                    target_dir.display(),
                    root_path.display()
                ),
                Some("folder_path"),
            ));
        }
        let target_base_name = target_canon
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string);

        if target_canon.is_file() {
            let file_name = target_canon
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            if ensure_within_root(&root_canon, &target_canon).is_ok()
                && is_video_file(&target_canon)
                && let Some(file_name) = file_name
                && !is_anime_extra_filename(&file_name)
                && !is_ignored_video_extra_filename(&file_name)
            {
                let size_bytes = match std::fs::metadata(&target_canon) {
                    Ok(m) => i64::try_from(m.len()).unwrap_or(i64::MAX),
                    Err(err) => {
                        return Ok(DiscoveryOutcome {
                            files: Vec::new(),
                            walk_errors: vec![format!(
                                "Failed reading metadata for '{}': {err}",
                                target_canon.display()
                            )],
                        });
                    }
                };
                return Ok(DiscoveryOutcome {
                    files: vec![DiscoveredVideoFile {
                        abs_path: target_canon,
                        relative_path: file_name.clone(),
                        file_name,
                        parent_dir_name: None,
                        size_bytes,
                    }],
                    walk_errors: Vec::new(),
                });
            }
            return Ok(DiscoveryOutcome {
                files: Vec::new(),
                walk_errors: Vec::new(),
            });
        }

        let mut files = Vec::new();
        let mut walk_errors = Vec::new();
        let recycle_bin_filter = Arc::new(recycle_bin);
        let walker = WalkDir::new(&target_canon)
            .follow_links(false)
            .skip_hidden(false)
            .sort(true)
            .max_depth(MAX_SCAN_DEPTH)
            .process_read_dir(move |_depth, _path, _state, children| {
                children.retain(|child_res| {
                    let Ok(entry) = child_res else {
                        return true;
                    };
                    if entry.file_type().is_symlink() {
                        return false;
                    }
                    if entry.file_type().is_dir() {
                        let name = entry.file_name().to_str().unwrap_or("");
                        if is_ignored_dir_name(name) {
                            return false;
                        }
                        if is_within_recycle_bin(&entry.path(), recycle_bin_filter.as_deref()) {
                            return false;
                        }
                    }
                    true
                });
            });

        for entry_res in walker {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    push_walk_error(&mut walk_errors, err.to_string());
                    continue;
                }
            };
            if let Some(err) = entry.read_children.as_ref().and_then(|rc| rc.error()) {
                push_walk_error(&mut walk_errors, err.to_string());
                continue;
            }
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if ensure_within_root(&root_canon, &path).is_err() || !is_video_file(&path) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_anime_extra_filename(file_name) || is_ignored_video_extra_filename(file_name) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&target_canon) else {
                continue;
            };
            let Ok(relative_path) = normalize_rel_path(rel) else {
                continue;
            };
            if relative_path.chars().count() > 512 {
                tracing::warn!(
                    path = %path.display(),
                    len = relative_path.chars().count(),
                    "skipping video file whose relative_path exceeds PostgreSQL VARCHAR(512) limit"
                );
                continue;
            }
            let size_bytes = match entry.metadata() {
                Ok(m) => i64::try_from(m.len()).unwrap_or(i64::MAX),
                Err(err) => {
                    push_walk_error(
                        &mut walk_errors,
                        format!("Failed reading metadata for '{}': {err}", path.display()),
                    );
                    continue;
                }
            };
            let parent_dir_name = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .map(str::to_string)
                .filter(|name| target_base_name.as_deref() != Some(name.as_str()));

            let file_name_owned = file_name.to_string();
            files.push(DiscoveredVideoFile {
                abs_path: path,
                relative_path,
                file_name: file_name_owned,
                parent_dir_name,
                size_bytes,
            });
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(DiscoveryOutcome { files, walk_errors })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Directory walk task panicked: {e}")))?
}

pub(in crate::scanner) async fn discover_unmatched_files(
    root_folder_id: RootFolderId,
    media_type: MediaType,
    rf_path: PathBuf,
    owned_dirs: HashSet<PathBuf>,
    recycle_bin: Option<PathBuf>,
    max_items: usize,
    cancel: &CancellationToken,
) -> Result<UnmatchedDiscoveryOutcome, CoreError> {
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let rf_canon = std::fs::canonicalize(&rf_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing root '{}': {e}",
                rf_path.display()
            ))
        })?;

        let mut out = Vec::new();
        let mut hit_cap = false;
        let mut walk_errors = Vec::new();
        let mut seen_show_folders: HashSet<String> = HashSet::new();
        let recycle_bin_filter = Arc::new(recycle_bin);
        let owned_dirs_arc = Arc::new(owned_dirs);
        let owned_dirs_filter = owned_dirs_arc.clone();
        let walker = WalkDir::new(&rf_canon)
            .follow_links(false)
            .skip_hidden(false)
            .sort(true)
            .max_depth(MAX_SCAN_DEPTH)
            .process_read_dir(move |_depth, _path, _state, children| {
                children.retain(|child_res| {
                    let Ok(entry) = child_res else {
                        return true;
                    };
                    if entry.file_type().is_symlink() {
                        return false;
                    }
                    if entry.file_type().is_dir() {
                        let name = entry.file_name().to_str().unwrap_or("");
                        let ignored = if entry.depth == 1 {
                            is_ignored_system_dir_name(name)
                        } else {
                            is_ignored_dir_name(name)
                        };
                        if ignored {
                            return false;
                        }
                        let entry_path = entry.path();
                        if is_within_recycle_bin(&entry_path, recycle_bin_filter.as_deref()) {
                            return false;
                        }
                        if owned_dirs_filter.contains(&entry_path) {
                            return false;
                        }
                    }
                    true
                });
            });

        for entry_res in walker {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest("Library scan cancelled".to_string()));
            }
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    push_walk_error(&mut walk_errors, err.to_string());
                    continue;
                }
            };
            if let Some(err) = entry.read_children.as_ref().and_then(|rc| rc.error()) {
                push_walk_error(&mut walk_errors, err.to_string());
                continue;
            }
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if owned_dirs_arc.contains(&path) {
                continue;
            }
            if ensure_within_root(&rf_canon, &path).is_err() || !is_video_file(&path) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_anime_extra_filename(file_name) || is_ignored_video_extra_filename(file_name) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&rf_canon) else {
                continue;
            };
            let Ok(relative_path) = normalize_rel_path(rel) else {
                continue;
            };
            if relative_path.chars().count() > 512 {
                tracing::warn!(
                    path = %path.display(),
                    len = relative_path.chars().count(),
                    "skipping video file whose relative_path exceeds PostgreSQL VARCHAR(512) limit"
                );
                continue;
            }
            if media_type != MediaType::Movie
                && let Some((first_segment, _)) = relative_path.split_once('/')
                && !seen_show_folders.insert(first_segment.to_string())
            {
                continue;
            }
            if out.len() >= max_items {
                hit_cap = true;
                break;
            }

            let parsed = parse_release_name(file_name);
            let parsed_episodes = if !parsed.episodes.is_empty() {
                parsed.episodes
            } else {
                parsed.episode.into_iter().collect()
            };
            let size_bytes = entry
                .metadata()
                .map(|m| i64::try_from(m.len()).unwrap_or(i64::MAX))
                .unwrap_or(0);

            out.push(UnmatchedFile {
                root_folder_id,
                relative_path,
                size_bytes,
                parsed_title: parsed.title,
                parsed_year: parsed.year,
                parsed_season: parsed.season,
                parsed_episodes,
            });
        }

        out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(UnmatchedDiscoveryOutcome {
            files: out,
            hit_cap,
            walk_errors,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Unmatched walk task panicked: {e}")))?
}
