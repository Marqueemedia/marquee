//! Completed download output-path safety validation, file walking, and import file planning.
//!
//! Owns `validate_output_path_safety`, `discover_output_files`, `match_bare_episode_in_folder`,
//! `has_unextracted_archives`, and `AcquisitionService::plan_import_files` (sample/extra filtering
//! and scene-first episode mapping). Does *not* execute file transfers (`import_exec`) or client
//! polling (`polling`).
//! Invariant: rejects symlinks, `..` traversal, protected system paths, and `data_dir` overlap.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use jwalk::WalkDir;
use marquee_db::entities::{episodes, media_items, tracked_downloads};
use marquee_domain::EpisodeId;
use marquee_domain::parser::{
    extract_bare_episode_number, extract_season_from_folder, is_anime_extra_filename,
    is_video_file, parse_release_name,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::acquisition::AcquisitionService;
use crate::acquisition::search::match_release_to_item_episodes;
use crate::error::CoreError;
use crate::media_fs::{
    is_forbidden_system_path, is_ignored_dir_name, is_ignored_video_extra_filename,
    is_probable_sample_filename, overlaps_data_dir, reject_ancestor_symlinks_for_field,
};

#[derive(Debug)]
pub(super) struct DiscoveredDownloadFiles {
    pub(super) all_paths: Vec<PathBuf>,
    pub(super) video_files: Vec<(PathBuf, Option<String>, u64)>,
}

fn is_archive_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "rar" | "zip" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso"
    ) {
        return true;
    }
    let bytes = lower.as_bytes();
    bytes.len() == 3
        && bytes[0] == b'r'
        && bytes[1].is_ascii_digit()
        && bytes[2].is_ascii_digit()
}

pub(super) enum ImportPlanOutcome {
    Ready(Vec<(PathBuf, Vec<EpisodeId>)>),
    AwaitingArchiveExtraction,
    NeedsManual(String),
}

pub(super) fn has_unextracted_archives(all_paths: &[PathBuf]) -> bool {
    all_paths.iter().any(|p| is_archive_path(p))
}

fn plan_series_import_files(
    media_type: &str,
    item_episodes: &[episodes::Model],
    video_files: &[(PathBuf, Option<String>, u64)],
    all_paths: &[PathBuf],
    td_ep_ids: &[EpisodeId],
) -> ImportPlanOutcome {
    let has_archives = has_unextracted_archives(all_paths);

    // Filter out obvious sample clips before single-file or episode mapping so a sample
    // sitting beside unextracted archives is never imported as the real episode(s).
    let non_sample_owned: Vec<(PathBuf, Option<String>, u64)>;
    let candidates: &[(PathBuf, Option<String>, u64)] = if video_files.iter().any(|(p, _, _)| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(is_probable_sample_filename)
    }) {
        non_sample_owned = video_files
            .iter()
            .filter(|(p, _, _)| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_none_or(|n| !is_probable_sample_filename(n))
            })
            .cloned()
            .collect();
        if non_sample_owned.is_empty() {
            if has_archives {
                return ImportPlanOutcome::AwaitingArchiveExtraction;
            }
            return ImportPlanOutcome::NeedsManual(
                "Download contains only sample video files".to_string(),
            );
        }
        &non_sample_owned
    } else {
        video_files
    };

    if candidates.len() == 1 && td_ep_ids.len() == 1 {
        return ImportPlanOutcome::Ready(vec![(candidates[0].0.clone(), td_ep_ids.to_vec())]);
    }

    let mut best_by_eps: BTreeMap<Vec<EpisodeId>, (PathBuf, u64)> = BTreeMap::new();
    let mut unmatched_files: Vec<String> = Vec::new();

    for (path, parent_dir, size_bytes) in candidates {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let parsed = parse_release_name(file_name);
        let (mut eps, _) = match_release_to_item_episodes(media_type, &parsed, item_episodes);

        if eps.is_empty()
            && let Some(dir_name) = parent_dir.as_deref()
        {
            eps = match_bare_episode_in_folder(dir_name, file_name, item_episodes);
        }

        if eps.is_empty() {
            unmatched_files.push(file_name.to_string());
            continue;
        }

        eps.sort_by_key(|e| e.as_i64());
        eps.dedup();

        // Deduplicate duplicate episode matches (e.g. `Show.S01E01.SAMPLE-GROUP.mkv` alongside
        // the real episode) by keeping the largest video file for each episode set.
        match best_by_eps.entry(eps) {
            Entry::Vacant(v) => {
                v.insert((path.clone(), *size_bytes));
            }
            Entry::Occupied(mut o) => {
                if *size_bytes > o.get().1 {
                    o.insert((path.clone(), *size_bytes));
                }
            }
        }
    }

    if best_by_eps.is_empty() {
        // Obfuscated single-episode NZBs often include a small sample video alongside the real
        // episode (`a1b2c3d4.mkv` + `a1b2c3d4-sample.mkv`). When this tracked download targets
        // exactly one known episode and no unextracted archives remain, fall back to the largest
        // non-sample video file instead of bouncing to NeedsManualImport.
        if td_ep_ids.len() == 1
            && !has_archives
            && let Some((largest_path, _, _)) = candidates.iter().max_by_key(|(_, _, sz)| *sz)
        {
            return ImportPlanOutcome::Ready(vec![(largest_path.clone(), td_ep_ids.to_vec())]);
        }
        if td_ep_ids.len() > 1 && has_archives {
            return ImportPlanOutcome::AwaitingArchiveExtraction;
        }
        if candidates.len() == 1 && td_ep_ids.len() > 1 {
            return ImportPlanOutcome::NeedsManual(
                "Single video file in multi-episode download could not be mapped to specific episode(s)"
                    .to_string(),
            );
        }
        let first = unmatched_files
            .first()
            .map(String::as_str)
            .unwrap_or("unknown");
        return ImportPlanOutcome::NeedsManual(format!(
            "Could not map completed file '{first}' to an episode"
        ));
    }

    let covered_eps: BTreeSet<EpisodeId> =
        best_by_eps.keys().flatten().copied().collect();
    if td_ep_ids.len() > 1 {
        let uncovered_count = td_ep_ids
            .iter()
            .filter(|eid| !covered_eps.contains(eid))
            .count();
        if uncovered_count > 0 && has_archives {
            return ImportPlanOutcome::AwaitingArchiveExtraction;
        }
        if uncovered_count > 0 && !unmatched_files.is_empty() {
            let preview = unmatched_files
                .iter()
                .take(3)
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            return ImportPlanOutcome::NeedsManual(format!(
                "Season pack partially matched ({uncovered_count} claimed episode(s) missing while {} unmatched video file(s) remain: {preview})",
                unmatched_files.len()
            ));
        }
    }

    if !unmatched_files.is_empty() {
        tracing::warn!(
            skipped_count = unmatched_files.len(),
            skipped_files = ?unmatched_files,
            matched_count = best_by_eps.len(),
            "CDH skipping unmatched stray/bonus video files while importing matched episodes"
        );
    }

    let mut plan: Vec<(PathBuf, Vec<EpisodeId>)> = best_by_eps
        .into_iter()
        .map(|(eps, (path, _))| (path, eps))
        .collect();
    plan.sort_by(|a, b| a.0.cmp(&b.0));
    ImportPlanOutcome::Ready(plan)
}

/// Fallback matcher for bare episode filenames (e.g. `01.mkv`) inside a season-named directory
/// (e.g. `Season 01`), enforcing strict scene-first precedence over canonical numbering.
pub(super) fn match_bare_episode_in_folder(
    dir_name: &str,
    file_name: &str,
    item_episodes: &[episodes::Model],
) -> Vec<EpisodeId> {
    let Some(folder_season) = extract_season_from_folder(dir_name) else {
        return Vec::new();
    };
    let Some(bare_ep) = extract_bare_episode_number(file_name) else {
        return Vec::new();
    };
    let mut scene_set = BTreeSet::new();
    for ep in item_episodes {
        if ep.scene_season_number == Some(folder_season)
            && ep.scene_episode_number == Some(bare_ep)
        {
            scene_set.insert(ep.id);
        }
    }
    if !scene_set.is_empty() {
        return scene_set.into_iter().map(EpisodeId::new).collect();
    }
    let mut canonical_set = BTreeSet::new();
    for ep in item_episodes {
        if ep.season_number == folder_season && ep.episode_number == bare_ep {
            canonical_set.insert(ep.id);
        }
    }
    canonical_set.into_iter().map(EpisodeId::new).collect()
}

impl AcquisitionService {
    pub(super) async fn plan_import_files(
        &self,
        td: &tracked_downloads::Model,
        disc: &DiscoveredDownloadFiles,
        td_ep_ids: &[EpisodeId],
    ) -> ImportPlanOutcome {
        let Some(item_id) = td.media_item_id else {
            return ImportPlanOutcome::NeedsManual(
                "Tracked download has no media_item_id".to_string(),
            );
        };
        let conn = self.db.read().conn();
        let item = match media_items::Entity::find_by_id(item_id).one(conn).await {
            Ok(Some(i)) => i,
            Ok(None) => {
                return ImportPlanOutcome::NeedsManual(
                    "Referenced media item does not exist".to_string(),
                );
            }
            Err(e) => return ImportPlanOutcome::NeedsManual(e.to_string()),
        };

        if item.media_type == "movie" {
            // Pick largest non-sample video file for single-movie release
            let mut best: Option<(u64, PathBuf)> = None;
            for (path, _, len) in &disc.video_files {
                let is_sample = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(is_probable_sample_filename);
                if is_sample {
                    continue;
                }
                if best.as_ref().is_none_or(|(b_len, _)| *len > *b_len) {
                    best = Some((*len, path.clone()));
                }
            }
            let Some((_, path)) = best else {
                return ImportPlanOutcome::NeedsManual(
                    "No non-sample movie video file found".to_string(),
                );
            };
            return ImportPlanOutcome::Ready(vec![(path, Vec::new())]);
        }

        let item_episodes = match episodes::Entity::find()
            .filter(episodes::Column::MediaItemId.eq(item.id))
            .order_by_asc(episodes::Column::SeasonNumber)
            .order_by_asc(episodes::Column::EpisodeNumber)
            .all(conn)
            .await
        {
            Ok(eps) => eps,
            Err(e) => return ImportPlanOutcome::NeedsManual(e.to_string()),
        };

        plan_series_import_files(
            &item.media_type,
            &item_episodes,
            &disc.video_files,
            &disc.all_paths,
            td_ep_ids,
        )
    }
}

pub(in crate::acquisition) fn validate_output_path_safety(
    output_path: &Path,
    data_dir: Option<&Path>,
) -> Result<(), CoreError> {
    if output_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "Completed download path cannot contain '..' components",
            Some("output_path"),
        ));
    }
    if is_forbidden_system_path(output_path) {
        return Err(CoreError::validation(
            format!(
                "Completed download path '{}' points to a protected system directory",
                output_path.display()
            ),
            Some("output_path"),
        ));
    }
    reject_ancestor_symlinks_for_field(output_path, "output_path")?;
    if let Some(dd) = data_dir
        && overlaps_data_dir(output_path, dd)
    {
        return Err(CoreError::validation(
            format!(
                "Completed download path '{}' cannot overlap Marquee's data directory",
                output_path.display()
            ),
            Some("output_path"),
        ));
    }
    Ok(())
}

pub(super) async fn discover_output_files(
    output_path: PathBuf,
    data_dir: Option<PathBuf>,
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
        validate_output_path_safety(&output_path, data_dir.as_deref())?;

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
        if let Ok(canon) = std::fs::canonicalize(&output_path) {
            if is_forbidden_system_path(&canon) {
                return Err(CoreError::validation(
                    format!(
                        "Completed download path '{}' resolves to a protected system directory",
                        output_path.display()
                    ),
                    Some("output_path"),
                ));
            }
            if let Some(ref dd) = data_dir
                && overlaps_data_dir(&canon, dd)
            {
                return Err(CoreError::validation(
                    format!(
                        "Completed download path '{}' resolves inside Marquee's data directory",
                        output_path.display()
                    ),
                    Some("output_path"),
                ));
            }
        }

        let mut all_paths = Vec::new();
        let mut video_files = Vec::new();

        if meta.file_type().is_file() {
            all_paths.push(output_path.clone());
            if is_video_file(&output_path)
                && let Some(name) = output_path.file_name().and_then(|s| s.to_str())
                && !is_anime_extra_filename(name)
                && !is_ignored_video_extra_filename(name)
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
            .skip_hidden(false)
            .sort(true)
            .max_depth(6)
            .process_read_dir(|_depth, _path, _state, children| {
                children.retain(|child_res| {
                    child_res
                        .as_ref()
                        .is_ok_and(|e| !e.file_type().is_symlink())
                });
            });

        for entry in walker.into_iter().filter_map(Result::ok) {
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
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
                && !is_ignored_video_extra_filename(name)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ep(id: i64, season: i32, episode: i32) -> episodes::Model {
        episodes::Model {
            id,
            media_item_id: 1,
            season_id: 1,
            season_number: season,
            episode_number: episode,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            tvdb_id: None,
            title: Some(format!("Ep {episode}")),
            overview: None,
            air_date: None,
            air_timestamp: None,
            runtime_mins: Some(45),
        }
    }

    #[test]
    fn season_pack_dedups_sample_by_largest_file_and_skips_stray_bonus_clips() {
        let eps = vec![mk_ep(101, 1, 1), mk_ep(102, 1, 2)];
        let td_eps = vec![EpisodeId::new(101), EpisodeId::new(102)];

        let video_files = vec![
            (
                PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GROUP.mkv"),
                Some("Show.S01".to_string()),
                2_000_000_000,
            ),
            // Sorts AFTER the real file alphabetically, but much smaller sample!
            (
                PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL.SAMPLE-GROUP.mkv"),
                Some("Show.S01".to_string()),
                45_000_000,
            ),
            (
                PathBuf::from("/dl/Show.S01/Show.S01E02.1080p.WEB-DL-GROUP.mkv"),
                Some("Show.S01".to_string()),
                2_100_000_000,
            ),
            // Unmatched stray bonus clip must NOT fail the whole season pack!
            (
                PathBuf::from("/dl/Show.S01/Bonus.Behind.The.Scenes.Interview.mkv"),
                Some("Show.S01".to_string()),
                120_000_000,
            ),
        ];

        let ImportPlanOutcome::Ready(plan) =
            plan_series_import_files("series", &eps, &video_files, &[], &td_eps)
        else {
            panic!("expected Ready import plan");
        };
        assert_eq!(plan.len(), 2);
        assert_eq!(
            plan[0],
            (
                PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GROUP.mkv"),
                vec![EpisodeId::new(101)]
            )
        );
        assert_eq!(
            plan[1],
            (
                PathBuf::from("/dl/Show.S01/Show.S01E02.1080p.WEB-DL-GROUP.mkv"),
                vec![EpisodeId::new(102)]
            )
        );
    }

    #[test]
    fn season_pack_rejects_one_file_fallback_when_unextracted_archives_exist() {
        let eps = vec![mk_ep(101, 1, 1), mk_ep(102, 1, 2)];
        let td_eps = vec![EpisodeId::new(101), EpisodeId::new(102)];
        let video_files = vec![(
            PathBuf::from("/dl/Show.S01/Show.S01.SAMPLE-GROUP.mkv"),
            Some("Show.S01".to_string()),
            30_000_000,
        )];
        let all_paths = vec![
            PathBuf::from("/dl/Show.S01/Show.S01.SAMPLE-GROUP.mkv"),
            PathBuf::from("/dl/Show.S01/Show.S01.rar"),
            PathBuf::from("/dl/Show.S01/Show.S01.r00"),
        ];

        assert!(matches!(
            plan_series_import_files("series", &eps, &video_files, &all_paths, &td_eps),
            ImportPlanOutcome::AwaitingArchiveExtraction
        ));
    }

    #[test]
    fn season_pack_partial_extraction_waits_and_unmatched_with_missing_ep_needs_manual() {
        let eps = vec![mk_ep(101, 1, 1), mk_ep(102, 1, 2)];
        let td_eps = vec![EpisodeId::new(101), EpisodeId::new(102)];
        let partial_videos = vec![(
            PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GRP.mkv"),
            Some("Show.S01".to_string()),
            1_800_000_000,
        )];
        let partial_archives = vec![
            PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GRP.mkv"),
            PathBuf::from("/dl/Show.S01/Show.S01E02.rar"),
        ];
        assert!(matches!(
            plan_series_import_files("series", &eps, &partial_videos, &partial_archives, &td_eps),
            ImportPlanOutcome::AwaitingArchiveExtraction
        ));

        let mixed_videos = vec![
            (
                PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GRP.mkv"),
                Some("Show.S01".to_string()),
                1_800_000_000,
            ),
            (
                PathBuf::from("/dl/Show.S01/obfuscated_second_episode.mkv"),
                Some("Show.S01".to_string()),
                1_700_000_000,
            ),
        ];
        let ImportPlanOutcome::NeedsManual(msg) =
            plan_series_import_files("series", &eps, &mixed_videos, &[], &td_eps)
        else {
            panic!("expected NeedsManual for partial pack with unmatched video");
        };
        assert!(msg.contains("partially matched"));
    }

    #[test]
    fn obfuscated_single_episode_with_sample_picks_largest_video() {
        let eps = vec![mk_ep(101, 1, 1)];
        let td_eps = vec![EpisodeId::new(101)];
        let video_files = vec![
            (
                PathBuf::from("/dl/job1/a1b2c3d4e5f6-sample.mkv"),
                Some("job1".to_string()),
                35_000_000,
            ),
            (
                PathBuf::from("/dl/job1/a1b2c3d4e5f6.mkv"),
                Some("job1".to_string()),
                2_400_000_000,
            ),
        ];

        let ImportPlanOutcome::Ready(plan) =
            plan_series_import_files("series", &eps, &video_files, &[], &td_eps)
        else {
            panic!("expected Ready import plan");
        };
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0, PathBuf::from("/dl/job1/a1b2c3d4e5f6.mkv"));
        assert_eq!(plan[0].1, vec![EpisodeId::new(101)]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn discover_output_files_rejects_ancestor_symlinks_and_data_dir_overlap() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let real_dl = tmp.path().join("downloads");
        let nested_real = real_dl.join("Release");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&nested_real).unwrap();
        std::fs::write(nested_real.join("Movie.2025.mkv"), b"video").unwrap();

        // Ancestor symlink pointing to real_dl -> rejected.
        let sym_ancestor = tmp.path().join("sym_dl");
        std::os::unix::fs::symlink(&real_dl, &sym_ancestor).unwrap();
        let err = discover_output_files(sym_ancestor.join("Release"), Some(data_dir.clone()))
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Validation { .. }));

        // Path inside data_dir -> rejected.
        let inside_data = data_dir.join("backups");
        std::fs::create_dir_all(&inside_data).unwrap();
        let err_data = discover_output_files(inside_data, Some(data_dir.clone()))
            .await
            .unwrap_err();
        assert!(matches!(err_data, CoreError::Validation { .. }));

        // Ancestor of data_dir -> rejected (overlaps data_dir).
        let err_anc = discover_output_files(tmp.path().to_path_buf(), Some(data_dir.clone()))
            .await
            .unwrap_err();
        assert!(matches!(err_anc, CoreError::Validation { .. }));

        // Clean sibling directory -> allowed.
        let ok = discover_output_files(nested_real, Some(data_dir))
            .await
            .unwrap();
        assert_eq!(ok.video_files.len(), 1);
    }

    #[test]
    fn single_file_in_multi_episode_pack_does_not_map_to_all_episodes() {
        let eps = vec![mk_ep(101, 1, 1), mk_ep(102, 1, 2), mk_ep(103, 1, 3)];
        let td_eps = vec![EpisodeId::new(101), EpisodeId::new(102), EpisodeId::new(103)];
        let video_files = vec![(
            PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GRP.mkv"),
            Some("Show.S01".to_string()),
            1_800_000_000,
        )];

        let ImportPlanOutcome::Ready(plan) =
            plan_series_import_files("series", &eps, &video_files, &[], &td_eps)
        else {
            panic!("expected Ready import plan");
        };
        assert_eq!(
            plan,
            vec![(
                PathBuf::from("/dl/Show.S01/Show.S01E01.1080p.WEB-DL-GRP.mkv"),
                vec![EpisodeId::new(101)]
            )]
        );

        let unknown_single = vec![(
            PathBuf::from("/dl/Show.S01/random_obfuscated.mkv"),
            Some("Show.S01".to_string()),
            1_800_000_000,
        )];
        let ImportPlanOutcome::NeedsManual(err) =
            plan_series_import_files("series", &eps, &unknown_single, &[], &td_eps)
        else {
            panic!("expected NeedsManual for unmapped single file in multi-ep pack");
        };
        assert!(err.contains("could not be mapped to specific episode"));
    }
}
