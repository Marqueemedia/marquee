use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use marquee_db::entities::{episodes, media_files, media_items, version_targets};
use marquee_domain::hygiene::{HygieneVerdict, inspect_file_paths};
use marquee_domain::parser::{ParsedRelease, is_video_file, parse_release_name};
use marquee_domain::quality::resolve_quality_name;
use marquee_domain::{EpisodeId, MediaItemId, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;

use crate::error::CoreError;
use crate::media_fs::load_hygiene_policy;

use super::ImportService;

const MAX_SCAN_DEPTH: usize = 4;
const MAX_SCAN_FILES: usize = 500;

#[derive(Debug, Clone, Serialize)]
pub struct ManualImportCandidateView {
    pub path: String,
    pub relative_path: String,
    pub name: String,
    pub size_bytes: u64,
    pub quality: String,
    pub parsed: ParsedRelease,
    pub media_item_id: Option<MediaItemId>,
    pub media_title: Option<String>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_ids: Vec<EpisodeId>,
    pub rejections: Vec<String>,
}

fn normalize_title_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn collect_video_files(root: &Path) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let mut out = Vec::new();
    if root.is_file() {
        let meta = std::fs::metadata(root)?;
        if is_video_file(root) {
            out.push((root.to_path_buf(), meta.len()));
        }
        return Ok(out);
    }

    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|d| d.path())).collect();
        children.sort();
        for path in children {
            if out.len() >= MAX_SCAN_FILES {
                break;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < MAX_SCAN_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() && is_video_file(&path) {
                out.push((path, meta.len()));
            }
        }
    }
    Ok(out)
}

impl ImportService {
    /// Read-only scan of a folder (or single video file) for manual import candidates.
    /// Parses filenames, evaluates hygiene policy, matches against local catalog items/targets/episodes,
    /// and reports any rejection reasons without mutating the filesystem or database.
    pub async fn scan_manual_import(
        &self,
        folder: &Path,
        version_target_id: Option<VersionTargetId>,
        filter_existing_files: bool,
    ) -> Result<Vec<ManualImportCandidateView>, CoreError> {
        if !folder.is_absolute()
            || folder
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(CoreError::validation(
                "folder must be an absolute path without parent traversal",
                Some("folder"),
            ));
        }

        let scan_root = folder.to_path_buf();
        let files = tokio::task::spawn_blocking(move || {
            if !scan_root.exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Folder or file does not exist",
                ));
            }
            collect_video_files(&scan_root)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Manual import scan panicked: {e}")))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CoreError::NotFound(format!("Path '{}' does not exist", folder.display()))
            } else {
                CoreError::BadRequest(format!("Failed to read '{}': {e}", folder.display()))
            }
        })?;

        if files.is_empty() {
            return Ok(Vec::new());
        }

        let hygiene_policy = load_hygiene_policy(&self.config_store).await?;
        let conn = self.db.read().conn();

        // Preload target/media context for matching.
        let fixed_target = if let Some(tid) = version_target_id {
            let Some(t) = version_targets::Entity::find_by_id(tid.as_i64())
                .one(conn)
                .await?
            else {
                return Err(CoreError::NotFound(format!(
                    "Version target {} not found",
                    tid.as_i64()
                )));
            };
            let item = media_items::Entity::find_by_id(t.media_item_id)
                .one(conn)
                .await?;
            Some((t, item))
        } else {
            None
        };

        let mut items_by_title: HashMap<String, Vec<(media_items::Model, Option<i64>)>> =
            HashMap::new();
        if fixed_target.is_none() {
            let all_items = media_items::Entity::find().all(conn).await?;
            let all_targets = version_targets::Entity::find().all(conn).await?;
            let mut default_target_by_item: HashMap<i64, i64> = HashMap::new();
            for t in all_targets {
                default_target_by_item.entry(t.media_item_id).or_insert(t.id);
            }
            for item in all_items {
                let key = normalize_title_key(&item.title);
                let tid = default_target_by_item.get(&item.id).copied();
                items_by_title.entry(key).or_default().push((item, tid));
            }
        }

        // Track existing filenames on the target if filtering existing files.
        let mut existing_names: HashSet<String> = HashSet::new();
        if filter_existing_files
            && let Some(tid) = version_target_id
        {
            let rows = media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.eq(tid.as_i64()))
                .all(conn)
                .await?;
            for r in rows {
                if let Some(fname) = Path::new(&r.relative_path).file_name().and_then(|s| s.to_str())
                {
                    existing_names.insert(fname.to_ascii_lowercase());
                }
            }
        }

        // Cache episodes per matched media_item_id.
        let mut episodes_cache: HashMap<i64, Vec<episodes::Model>> = HashMap::new();

        let mut candidates = Vec::with_capacity(files.len());
        for (path, size_bytes) in files {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            if filter_existing_files && existing_names.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let relative_path = path
                .strip_prefix(folder)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| name.clone());

            let parsed = parse_release_name(&name);
            let quality = resolve_quality_name(&parsed);

            let mut rejections = Vec::new();
            let rel_ref = relative_path.as_str();
            match inspect_file_paths(&[rel_ref], &hygiene_policy) {
                HygieneVerdict::Clean => {}
                HygieneVerdict::PackedArchiveOnly => {
                    rejections.push("Packed archive only (no video files)".to_string());
                }
                HygieneVerdict::Blocked { reason, .. } => {
                    rejections.push(reason);
                }
            }
            if size_bytes == 0 {
                rejections.push("File is empty (0 bytes)".to_string());
            }

            let (matched_item_id, matched_title, matched_target_id) =
                if let Some((ref t, ref item_opt)) = fixed_target {
                    (
                        Some(MediaItemId::new(t.media_item_id)),
                        item_opt.as_ref().map(|m| m.title.clone()),
                        Some(VersionTargetId::new(t.id)),
                    )
                } else {
                    let key = normalize_title_key(&parsed.title);
                    let best = items_by_title.get(&key).and_then(|list| {
                        list.iter()
                            .find(|(m, _)| {
                                parsed.year.is_none()
                                    || m.year.is_none()
                                    || m.year == parsed.year
                            })
                            .or_else(|| list.first())
                    });
                    match best {
                        Some((m, tid)) => (
                            Some(MediaItemId::new(m.id)),
                            Some(m.title.clone()),
                            tid.map(VersionTargetId::new),
                        ),
                        None => (None, None, None),
                    }
                };

            let mut matched_ep_ids = Vec::new();
            if let Some(mid) = matched_item_id {
                let is_episodic = parsed.season.is_some()
                    || parsed.episode.is_some()
                    || !parsed.episodes.is_empty()
                    || parsed.absolute_episode.is_some();
                if is_episodic {
                    let eps = if let Some(cached) = episodes_cache.get(&mid.as_i64()) {
                        cached
                    } else {
                        let loaded = episodes::Entity::find()
                            .filter(episodes::Column::MediaItemId.eq(mid.as_i64()))
                            .all(conn)
                            .await?;
                        episodes_cache.entry(mid.as_i64()).or_insert(loaded)
                    };
                    if let Some(season_num) = parsed.season {
                        let ep_nums: Vec<i32> = if !parsed.episodes.is_empty() {
                            parsed.episodes.clone()
                        } else if let Some(ep) = parsed.episode {
                            vec![ep]
                        } else {
                            Vec::new()
                        };
                        for ep_num in ep_nums {
                            if let Some(ep) = eps.iter().find(|e| {
                                e.season_number == season_num && e.episode_number == ep_num
                            }) {
                                matched_ep_ids.push(EpisodeId::new(ep.id));
                            }
                        }
                    } else if let Some(abs_ep) = parsed.absolute_episode
                        && let Some(ep) = eps.iter().find(|e| e.absolute_number == Some(abs_ep))
                    {
                        matched_ep_ids.push(EpisodeId::new(ep.id));
                    }
                }
            } else {
                rejections.push("Unable to match file to a local catalog item".to_string());
            }

            candidates.push(ManualImportCandidateView {
                path: path.to_string_lossy().to_string(),
                relative_path,
                name,
                size_bytes,
                quality,
                parsed,
                media_item_id: matched_item_id,
                media_title: matched_title,
                version_target_id: matched_target_id,
                episode_ids: matched_ep_ids,
                rejections,
            });
        }

        Ok(candidates)
    }
}
