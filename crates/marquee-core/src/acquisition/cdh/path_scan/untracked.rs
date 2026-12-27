//! Untracked catalog matching and import execution for path-scoped completed download scans.
//!
//! Owns `AcquisitionService::import_untracked_from_path_scan`. Does *not* own tracked download
//! lookup/import (`path_scan::tracked`).
//! Invariants: unconditionally skips `is_probable_sample_filename` files (even in sample-only
//! directories) and refuses ambiguous catalog matches across distinct media items.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use marquee_db::entities::{episodes, libraries, version_targets};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{EpisodeId, MediaType, VersionTargetId};
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;

use super::super::CdhCycleSummary;
use super::super::discovery::{DiscoveredDownloadFiles, match_bare_episode_in_folder};
use super::DownloadedPathScanRequest;
use crate::acquisition::search::{CatalogMatchIndex, match_release_to_item_episodes};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::is_probable_sample_filename;

impl AcquisitionService {
    pub(super) async fn import_untracked_from_path_scan(
        &self,
        req: &DownloadedPathScanRequest,
        disc: &DiscoveredDownloadFiles,
        effective_mode: ImportMode,
        cancel: &CancellationToken,
        mut summary: CdhCycleSummary,
    ) -> Result<CdhCycleSummary, CoreError> {
        let (targets_by_item, catalog, episodes_by_item) = {
            let conn = self.db.read().conn();
            let allowed_lib_ids: Vec<i64> = libraries::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .filter(|lib| {
                    if let Some(req_lib) = req.library_id
                        && lib.id != req_lib.as_i64()
                    {
                        return false;
                    }
                    if !req.media_types.is_empty() {
                        let Ok(mt) = lib.media_type.parse::<MediaType>() else {
                            return false;
                        };
                        if !req.media_types.contains(&mt) {
                            return false;
                        }
                    }
                    true
                })
                .map(|l| l.id)
                .collect();

            if allowed_lib_ids.is_empty() {
                return Ok(summary);
            }

            let mut scoped_targets = Vec::new();
            for chunk in allowed_lib_ids.chunks(SQL_IN_CHUNK_SIZE) {
                scoped_targets.extend(
                    version_targets::Entity::find()
                        .filter(version_targets::Column::LibraryId.is_in(chunk.iter().copied()))
                        .order_by_desc(version_targets::Column::Monitored)
                        .order_by_asc(version_targets::Column::Id)
                        .all(conn)
                        .await?,
                );
            }
            if scoped_targets.is_empty() {
                return Ok(summary);
            }

            let mut targets_by_item: HashMap<i64, Vec<version_targets::Model>> = HashMap::new();
            let mut item_id_set = BTreeSet::new();
            for t in scoped_targets {
                item_id_set.insert(t.media_item_id);
                targets_by_item.entry(t.media_item_id).or_default().push(t);
            }
            let item_ids: Vec<i64> = item_id_set.into_iter().collect();

            let catalog = CatalogMatchIndex::load(conn, &item_ids, false).await?;

            let episodic_ids: Vec<i64> = catalog
                .items_by_id
                .values()
                .filter(|m| m.media_type != "movie")
                .map(|m| m.id)
                .collect();
            let mut episodes_by_item: HashMap<i64, Vec<episodes::Model>> = HashMap::new();
            for chunk in episodic_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for ep in episodes::Entity::find()
                    .filter(episodes::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .order_by_asc(episodes::Column::SeasonNumber)
                    .order_by_asc(episodes::Column::EpisodeNumber)
                    .all(conn)
                    .await?
                {
                    episodes_by_item.entry(ep.media_item_id).or_default().push(ep);
                }
            }

            (targets_by_item, catalog, episodes_by_item)
        };

        let scan_dir_name = req
            .scan_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string);

        let match_item_for_parsed = |parsed: &marquee_domain::parser::ParsedRelease| {
            let ids = catalog.find_by_title(&parsed.title);
            let mut compatible = ids
                .into_iter()
                .filter_map(|id| catalog.items_by_id.get(&id))
                .filter(|m| {
                    parsed.year.is_none()
                        || m.year.is_none()
                        || m.year
                            .zip(parsed.year)
                            .is_some_and(|(my, py)| my.abs_diff(py) <= 1)
                });
            let first = compatible.next()?;
            if compatible.next().is_some() {
                return None;
            }
            Some(first)
        };

        let mut best_plan: BTreeMap<(i64, Vec<EpisodeId>), (PathBuf, u64, String)> = BTreeMap::new();

        for (video_path, parent_dir, size_bytes) in &disc.video_files {
            let file_name = video_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            // Always skip sample files even when the folder contains nothing else.
            if is_probable_sample_filename(file_name) {
                continue;
            }

            let parsed_file = parse_release_name(file_name);
            let mut matched_item = match_item_for_parsed(&parsed_file);
            let mut effective_parsed = parsed_file.clone();
            let mut source_title = file_name.to_string();

            if matched_item.is_none() {
                for folder_hint in [parent_dir.as_deref(), scan_dir_name.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    let parsed_dir = parse_release_name(folder_hint);
                    if let Some(item) = match_item_for_parsed(&parsed_dir) {
                        matched_item = Some(item);
                        source_title = folder_hint.to_string();
                        if effective_parsed.season.is_none()
                            && effective_parsed.episode.is_none()
                            && effective_parsed.episodes.is_empty()
                            && effective_parsed.air_date.is_none()
                            && effective_parsed.absolute_episode.is_none()
                        {
                            effective_parsed = parsed_dir;
                        }
                        break;
                    }
                }
            }

            let Some(item) = matched_item else {
                continue;
            };
            let Some(target) = targets_by_item.get(&item.id).and_then(|ts| ts.first()) else {
                continue;
            };

            let ep_ids = if item.media_type == "movie" {
                Vec::new()
            } else {
                let item_eps = episodes_by_item
                    .get(&item.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let (mut eps, _) =
                    match_release_to_item_episodes(&item.media_type, &effective_parsed, item_eps);
                if eps.is_empty()
                    && let Some(dir_name) = parent_dir.as_deref().or(scan_dir_name.as_deref())
                {
                    eps = match_bare_episode_in_folder(dir_name, file_name, item_eps);
                }
                if eps.is_empty() {
                    continue;
                }
                eps.sort_by_key(|e| e.as_i64());
                eps.dedup();
                eps
            };

            let key = (target.id, ep_ids);
            match best_plan.entry(key) {
                Entry::Vacant(v) => {
                    v.insert((video_path.clone(), *size_bytes, source_title));
                }
                Entry::Occupied(mut o) => {
                    if *size_bytes > o.get().1 {
                        o.insert((video_path.clone(), *size_bytes, source_title));
                    }
                }
            }
        }

        for ((target_id_raw, ep_ids), (video_path, _, source_title)) in best_plan {
            if cancel.is_cancelled() {
                return Err(CoreError::BadRequest(
                    "Path-scoped CDH scan cancelled".into(),
                ));
            }
            match self
                .importer
                .import_file(ImportFileRequest {
                    source_path: video_path.clone(),
                    version_target_id: VersionTargetId::new(target_id_raw),
                    episode_ids: ep_ids,
                    mode: effective_mode,
                    replace_existing: true,
                    tracked_download_id: None,
                    source_title: Some(source_title),
                    protocol: None,
                    indexer_name: None,
                    download_client_name: None,
                })
                .await
            {
                Ok(_) => {
                    summary.imported += 1;
                }
                Err(err) => {
                    summary.needs_manual += 1;
                    let name = video_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file");
                    summary
                        .errors
                        .push(format!("{name}: {}", redact_urls_in_text(&err.to_string())));
                }
            }
        }

        if summary.imported > 0 {
            self.events.publish(DomainEvent::QueueUpdated);
        }
        Ok(summary)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use marquee_db::entities::{libraries, media_items, root_folders, version_targets};
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::MediaType;
    use sea_orm::{ActiveModelTrait, Set};
    use tokio_util::sync::CancellationToken;

    use super::super::DownloadedPathScanRequest;
    use crate::importer::ImportMode;
    use crate::{AppRuntime, SecretKey};

    #[tokio::test]
    async fn sample_only_untracked_path_scan_skips_sample_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("sample_only_scan.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();

        let lib_root = dir.path().join("movies");
        let scan_dir = dir.path().join("incoming");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&scan_dir).unwrap();
        let sample_file = scan_dir.join("Dune.2021.1080p.SAMPLE.mkv");
        std::fs::write(&sample_file, b"sample-video-bytes").unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        db.write_tx(|tx| {
            let lib_root_str = lib_root_str.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(lib_root_str),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    year: Set(Some(2021)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Dune (2021)".to_string()),
                    monitored: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

        let summary = rt
            .acquisition
            .process_downloaded_path_scan(
                DownloadedPathScanRequest {
                    scan_path: scan_dir,
                    download_client_id: None,
                    import_mode: ImportMode::Auto,
                    media_types: vec![MediaType::Movie],
                    library_id: None,
                },
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(summary.imported, 0);
        assert!(sample_file.exists(), "sample-only file must never be moved or imported");
    }
}
