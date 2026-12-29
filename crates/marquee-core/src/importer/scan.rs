//! Read-only directory scanner for manual import candidate discovery and catalog matching.
//!
//! Owns `ImportService::scan_manual_import` and `ManualImportCandidateView`, parsing filenames,
//! checking hygiene policy, and matching candidates against local items, targets, and episodes.
//! Does *not* mutate files or DB state (`importer::import_flow`, `acquisition::cdh::manual_import`).
//! Invariants: bounded depth/file caps, rejects `..` traversal, symlinks, system paths, and `data_dir`.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use marquee_db::entities::{episodes, media_aliases, media_files, media_items, version_targets};
use marquee_domain::hygiene::{HygieneVerdict, inspect_file_paths};
use marquee_domain::parser::{
    ParsedRelease, is_anime_extra_filename, is_video_file, parse_release_name,
};
use marquee_domain::quality::resolve_quality_name;
use marquee_domain::{EpisodeId, MediaItemId, VersionTargetId};
use marquee_integrations::indexers::sanitize_indexer_search_query;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;

use crate::acquisition::search::match_release_to_item_episodes;
use crate::error::CoreError;
use crate::media_fs::{
    is_forbidden_system_path, is_ignored_dir_name, is_within_data_dir, load_hygiene_policy,
    reject_ancestor_symlinks_for_field,
};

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

fn normalize_title_keys(raw: &str) -> Vec<String> {
    let sanitized = sanitize_indexer_search_query(raw);
    let compact: String = sanitized
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if compact.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![compact.clone()];
    let lower_words = sanitized.to_lowercase();
    if lower_words.contains(" and ") {
        let dropped: String = lower_words
            .split_whitespace()
            .filter(|&w| w != "and")
            .flat_map(|w| w.chars().filter(|c| c.is_alphanumeric()))
            .collect();
        if !dropped.is_empty() && dropped != compact {
            keys.push(dropped);
        }
    }
    keys
}

fn collect_video_files(root: &Path, skip_data_dir: Option<&Path>) -> std::io::Result<Vec<(PathBuf, u64)>> {
    let skip_canon = skip_data_dir.and_then(|d| std::fs::canonicalize(d).ok());
    let mut out = Vec::new();
    let root_meta = std::fs::symlink_metadata(root)?;
    if root_meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Symlink scan roots are not permitted",
        ));
    }
    if root_meta.is_file() {
        if is_video_file(root)
            && root
                .file_name()
                .and_then(|s| s.to_str())
                .is_none_or(|n| !is_anime_extra_filename(n))
        {
            out.push((root.to_path_buf(), root_meta.len()));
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
                if let Some(dd) = skip_data_dir
                    && (is_within_data_dir(&path, dd)
                        || skip_canon
                            .as_deref()
                            .is_some_and(|dc| std::fs::canonicalize(&path).ok().as_deref() == Some(dc)))
                {
                    continue;
                }
                let skip_dir = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(is_ignored_dir_name);
                if !skip_dir && depth < MAX_SCAN_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file()
                && is_video_file(&path)
                && path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_none_or(|n| !is_anime_extra_filename(n))
            {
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
        let check_data_dir = self.data_dir.clone();
        let files = tokio::task::spawn_blocking(move || -> Result<Vec<(PathBuf, u64)>, CoreError> {
            if is_forbidden_system_path(&scan_root) {
                return Err(CoreError::validation(
                    format!(
                        "Scanning protected system path '{}' is not permitted",
                        scan_root.display()
                    ),
                    Some("folder"),
                ));
            }
            reject_ancestor_symlinks_for_field(&scan_root, "folder")?;
            if let Some(ref dd) = check_data_dir
                && is_within_data_dir(&scan_root, dd)
            {
                return Err(CoreError::validation(
                    format!(
                        "Scanning Marquee's data directory '{}' is not permitted",
                        scan_root.display()
                    ),
                    Some("folder"),
                ));
            }
            let meta = std::fs::symlink_metadata(&scan_root).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    CoreError::NotFound(format!("Path '{}' does not exist", scan_root.display()))
                } else {
                    CoreError::BadRequest(format!("Failed to read '{}': {e}", scan_root.display()))
                }
            })?;
            if meta.file_type().is_symlink() {
                return Err(CoreError::validation(
                    format!("Symlink path '{}' is not permitted", scan_root.display()),
                    Some("folder"),
                ));
            }
            collect_video_files(&scan_root, check_data_dir.as_deref()).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    CoreError::NotFound(format!("Path '{}' does not exist", scan_root.display()))
                } else {
                    CoreError::BadRequest(format!("Failed to read '{}': {e}", scan_root.display()))
                }
            })
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Manual import scan panicked: {e}")))??;

        // Validate version_target_id BEFORE returning early on an empty directory.
        let conn = self.db.read().conn();
        let fixed_target = if let Some(tid) = version_target_id {
            if tid.as_i64() <= 0 {
                return Err(CoreError::validation(
                    "version_target_id must be a positive integer",
                    Some("version_target_id"),
                ));
            }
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

        if files.is_empty() {
            return Ok(Vec::new());
        }

        let hygiene_policy = load_hygiene_policy(&self.config_store).await?;

        let mut items_by_title: HashMap<String, Vec<(media_items::Model, Option<i64>)>> =
            HashMap::new();
        if fixed_target.is_none() {
            let all_items = media_items::Entity::find().all(conn).await?;
            let all_aliases = media_aliases::Entity::find().all(conn).await?;
            let all_targets = version_targets::Entity::find()
                .order_by_asc(version_targets::Column::Id)
                .all(conn)
                .await?;
            let mut default_target_by_item: HashMap<i64, (i64, bool)> = HashMap::new();
            for t in all_targets {
                let is_default = t.label.eq_ignore_ascii_case("Default");
                match default_target_by_item.get(&t.media_item_id) {
                    None => {
                        default_target_by_item.insert(t.media_item_id, (t.id, is_default));
                    }
                    Some((_, false)) if is_default => {
                        default_target_by_item.insert(t.media_item_id, (t.id, true));
                    }
                    _ => {}
                }
            }
            let mut item_by_id: HashMap<i64, (media_items::Model, Option<i64>)> =
                HashMap::with_capacity(all_items.len());
            for item in all_items {
                let tid = default_target_by_item.get(&item.id).map(|(id, _)| *id);
                for key in normalize_title_keys(&item.title) {
                    items_by_title
                        .entry(key)
                        .or_default()
                        .push((item.clone(), tid));
                }
                item_by_id.insert(item.id, (item, tid));
            }
            for alias in all_aliases {
                if let Some((item, tid)) = item_by_id.get(&alias.media_item_id) {
                    for key in normalize_title_keys(&alias.alias) {
                        let list = items_by_title.entry(key).or_default();
                        if !list.iter().any(|(m, _)| m.id == item.id) {
                            list.push((item.clone(), *tid));
                        }
                    }
                }
            }
        }

        // Track existing filenames (both current basename and `original_filename`) lazily per target.
        let mut existing_names_by_target: HashMap<i64, HashSet<String>> = HashMap::new();
        if filter_existing_files
            && let Some(tid) = version_target_id
        {
            existing_names_by_target.insert(
                tid.as_i64(),
                load_existing_filenames_for_target(conn, tid.as_i64()).await?,
            );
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
            let name_lower = name.to_ascii_lowercase();
            if filter_existing_files
                && let Some(tid) = version_target_id
                && existing_names_by_target
                    .get(&tid.as_i64())
                    .is_some_and(|set| set.contains(&name_lower))
            {
                continue;
            }
            let relative_path = path
                .strip_prefix(folder)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| name.clone());

            let parsed = parse_release_name(&name);
            let quality = resolve_quality_name(&parsed);
            let is_episodic = parsed.season.is_some()
                || parsed.episode.is_some()
                || !parsed.episodes.is_empty()
                || parsed.air_date.is_some()
                || parsed.absolute_episode.is_some();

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

            let (matched_item_id, matched_title, matched_media_type, matched_target_id) =
                if let Some((ref t, ref item_opt)) = fixed_target {
                    (
                        Some(MediaItemId::new(t.media_item_id)),
                        item_opt.as_ref().map(|m| m.title.clone()),
                        item_opt.as_ref().map(|m| m.media_type.clone()),
                        Some(VersionTargetId::new(t.id)),
                    )
                } else {
                    let best = normalize_title_keys(&parsed.title)
                        .into_iter()
                        .find_map(|key| {
                            items_by_title.get(&key).and_then(|list| {
                                let year_ok = |m: &media_items::Model| {
                                    parsed.year.is_none()
                                        || m.year.is_none()
                                        || m.year
                                            .zip(parsed.year)
                                            .is_some_and(|(my, py)| (my - py).abs() <= 1)
                                };
                                let type_ok = |m: &media_items::Model| {
                                    if is_episodic {
                                        m.media_type != "movie"
                                    } else {
                                        m.media_type == "movie"
                                    }
                                };
                                list.iter()
                                    .find(|(m, _)| type_ok(m) && year_ok(m))
                                    .or_else(|| list.iter().find(|(m, _)| type_ok(m)))
                                    .or_else(|| list.iter().find(|(m, _)| year_ok(m)))
                                    .or_else(|| list.first())
                            })
                        });
                    match best {
                        Some((m, tid)) => (
                            Some(MediaItemId::new(m.id)),
                            Some(m.title.clone()),
                            Some(m.media_type.clone()),
                            tid.map(VersionTargetId::new),
                        ),
                        None => (None, None, None, None),
                    }
                };

            if filter_existing_files
                && version_target_id.is_none()
                && let Some(mtid) = matched_target_id
            {
                let key = mtid.as_i64();
                let set = match existing_names_by_target.entry(key) {
                    std::collections::hash_map::Entry::Occupied(o) => o.into_mut(),
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(load_existing_filenames_for_target(conn, key).await?)
                    }
                };
                if set.contains(&name_lower) {
                    continue;
                }
            }

            let mut matched_ep_ids = Vec::new();
            if let Some(mid) = matched_item_id {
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
                    let mtype = matched_media_type.as_deref().unwrap_or("series");
                    let (eps_matched, _) = match_release_to_item_episodes(mtype, &parsed, eps);
                    matched_ep_ids = eps_matched;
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

async fn load_existing_filenames_for_target(
    conn: &sea_orm::DatabaseConnection,
    target_id: i64,
) -> Result<HashSet<String>, CoreError> {
    let rows = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target_id))
        .all(conn)
        .await?;
    let mut names = HashSet::new();
    for r in rows {
        if let Some(fname) = Path::new(&r.relative_path)
            .file_name()
            .and_then(|s| s.to_str())
        {
            names.insert(fname.to_ascii_lowercase());
        }
        if let Some(ref orig) = r.original_filename
            && let Some(fname) = Path::new(orig.trim()).file_name().and_then(|s| s.to_str())
            && !fname.is_empty()
        {
            names.insert(fname.to_ascii_lowercase());
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_title_keys_handles_ampersands_apostrophes_and_diacritics() {
        let dnd_keys = normalize_title_keys("Dungeons & Dragons: Honor Among Thieves");
        assert!(dnd_keys.contains(&"dungeonsanddragonshonoramongthieves".to_string()));
        assert!(dnd_keys.contains(&"dungeonsdragonshonoramongthieves".to_string()));

        assert_eq!(
            normalize_title_keys("Dungeons.and.Dragons.Honor.Among.Thieves")[0],
            "dungeonsanddragonshonoramongthieves"
        );
        assert_eq!(
            normalize_title_keys("Ocean's Eleven"),
            normalize_title_keys("Oceans.Eleven")
        );
        assert_eq!(
            normalize_title_keys("Amélie"),
            normalize_title_keys("Amelie")
        );
    }

    #[test]
    fn collect_video_files_skips_sample_dirs_and_anime_extras() {
        let tmp = tempfile::tempdir().unwrap();
        let sample_dir = tmp.path().join("Sample");
        std::fs::create_dir_all(&sample_dir).unwrap();
        std::fs::write(sample_dir.join("Movie.Sample.mkv"), b"sample").unwrap();
        std::fs::write(tmp.path().join("Show - NCOP1 (1080p).mkv"), b"op").unwrap();
        std::fs::write(tmp.path().join("The.Daily.Show.2026.03.15.1080p.mkv"), b"ep").unwrap();

        let files = collect_video_files(tmp.path(), None).unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0].0.ends_with("The.Daily.Show.2026.03.15.1080p.mkv"));
    }
}
