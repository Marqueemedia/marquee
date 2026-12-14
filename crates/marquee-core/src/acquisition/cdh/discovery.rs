use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use marquee_db::entities::{episodes, media_items, tracked_downloads};
use marquee_domain::EpisodeId;
use marquee_domain::parser::{
    extract_bare_episode_number, extract_season_from_folder, is_anime_extra_filename,
    is_video_file, parse_release_name,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use walkdir::WalkDir;

use crate::acquisition::AcquisitionService;
use crate::acquisition::search::match_release_to_item_episodes;
use crate::error::CoreError;
use crate::media_fs::is_ignored_dir_name;

pub(super) struct DiscoveredDownloadFiles {
    pub(super) all_paths: Vec<PathBuf>,
    pub(super) video_files: Vec<(PathBuf, Option<String>, u64)>,
}

impl AcquisitionService {
    pub(super) async fn plan_import_files(
        &self,
        td: &tracked_downloads::Model,
        video_files: &[(PathBuf, Option<String>, u64)],
        td_ep_ids: &[EpisodeId],
    ) -> Result<Vec<(PathBuf, Vec<EpisodeId>)>, String> {
        let Some(item_id) = td.media_item_id else {
            return Err("Tracked download has no media_item_id".to_string());
        };
        let conn = self.db.read().conn();
        let item = media_items::Entity::find_by_id(item_id)
            .one(conn)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Referenced media item does not exist".to_string())?;

        if item.media_type == "movie" {
            // Pick largest video file for single-movie release
            let mut best: Option<(u64, PathBuf)> = None;
            for (path, _, len) in video_files {
                if best.as_ref().is_none_or(|(b_len, _)| *len > *b_len) {
                    best = Some((*len, path.clone()));
                }
            }
            let Some((_, path)) = best else {
                return Err("No movie video file found".to_string());
            };
            return Ok(vec![(path, Vec::new())]);
        }

        if video_files.len() == 1 && !td_ep_ids.is_empty() {
            return Ok(vec![(video_files[0].0.clone(), td_ep_ids.to_vec())]);
        }

        let item_episodes = episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(item.id))
            .order_by_asc(episodes::Column::SeasonNumber)
            .order_by_asc(episodes::Column::EpisodeNumber)
            .all(conn)
            .await
            .map_err(|e| e.to_string())?;

        let mut plan = Vec::with_capacity(video_files.len());
        for (path, parent_dir, _) in video_files {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let parsed = parse_release_name(file_name);
            let (mut eps, _) =
                match_release_to_item_episodes(&item.media_type, &parsed, &item_episodes);

            if eps.is_empty()
                && let Some(dir_name) = parent_dir.as_deref()
                && let Some(folder_season) = extract_season_from_folder(dir_name)
                && let Some(bare_ep) = extract_bare_episode_number(file_name)
            {
                let mut scene_set = BTreeSet::new();
                for ep in &item_episodes {
                    if ep.scene_season_number == Some(folder_season)
                        && ep.scene_episode_number == Some(bare_ep)
                    {
                        scene_set.insert(ep.id);
                    }
                }
                if !scene_set.is_empty() {
                    eps = scene_set.into_iter().map(EpisodeId::new).collect();
                } else {
                    let mut canonical_set = BTreeSet::new();
                    for ep in &item_episodes {
                        if ep.season_number == folder_season && ep.episode_number == bare_ep {
                            canonical_set.insert(ep.id);
                        }
                    }
                    eps = canonical_set.into_iter().map(EpisodeId::new).collect();
                }
            }

            if eps.is_empty() {
                return Err(format!(
                    "Could not map completed file '{}' to an episode",
                    file_name
                ));
            }
            plan.push((path.clone(), eps));
        }

        Ok(plan)
    }
}

pub(super) async fn discover_output_files(
    output_path: PathBuf,
) -> Result<DiscoveredDownloadFiles, CoreError> {
    if output_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "Completed download path cannot contain '..' components",
            Some("output_path"),
        ));
    }
    tokio::task::spawn_blocking(move || {
        let meta = std::fs::symlink_metadata(&output_path).map_err(|e| {
            CoreError::NotFound(format!(
                "Output path '{}' does not exist: {e}",
                output_path.display()
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CoreError::validation(
                "Completed download path cannot be a symlink",
                Some("output_path"),
            ));
        }

        let mut all_paths = Vec::new();
        let mut video_files = Vec::new();

        if meta.file_type().is_file() {
            all_paths.push(output_path.clone());
            if is_video_file(&output_path)
                && let Some(name) = output_path.file_name().and_then(|s| s.to_str())
                && !is_anime_extra_filename(name)
            {
                let parent = output_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .map(str::to_string);
                video_files.push((output_path, parent, meta.len()));
            }
            return Ok(DiscoveredDownloadFiles {
                all_paths,
                video_files,
            });
        }

        let walker = WalkDir::new(&output_path)
            .follow_links(false)
            .max_depth(6)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                !e.file_type().is_symlink()
            });

        for entry in walker.filter_map(Result::ok) {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path().to_path_buf();
            all_paths.push(p.clone());

            let in_ignored_dir = p
                .strip_prefix(&output_path)
                .ok()
                .and_then(Path::parent)
                .is_some_and(|rel| {
                    rel.components()
                        .any(|c| c.as_os_str().to_str().is_some_and(is_ignored_dir_name))
                });
            if in_ignored_dir {
                continue;
            }

            if is_video_file(&p)
                && let Some(name) = p.file_name().and_then(|s| s.to_str())
                && !is_anime_extra_filename(name)
            {
                let parent = p
                    .parent()
                    .and_then(|par| par.file_name())
                    .and_then(|s| s.to_str())
                    .map(str::to_string);
                let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
                video_files.push((p, parent, size_bytes));
            }
        }
        video_files.sort_by(|a, b| a.0.cmp(&b.0));

        Ok(DiscoveredDownloadFiles {
            all_paths,
            video_files,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Discovery task panicked: {e}")))?
}
