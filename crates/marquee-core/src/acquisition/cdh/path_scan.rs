//! Path-scoped completed download scanning and import execution for external unpackers (Unpackerr).
//!
//! Owns `DownloadedPathScanRequest` and `AcquisitionService::process_downloaded_path_scan`,
//! supporting Arr v3 `DownloadedMoviesScan` and `DownloadedEpisodesScan` commands with explicit
//! `path`, optional `downloadClientId`, and `importMode`. Does *not* own full client polling
//! (`cycle.rs`) or interactive manual-import previews (`importer::scan`).
//! Invariants: blocks in `read_only_mode`, validates paths in `spawn_blocking` outside write TXs,
//! protects seeding torrents under `ImportMode::Auto`, and enforces command media-type/library scope.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, PathBuf};

use marquee_db::entities::{
    download_clients, episodes, indexers, libraries, tracked_downloads, version_targets,
};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::parse_release_name;
use marquee_domain::{
    DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, LibraryId,
    MediaType, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::QueueItem;
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use tokio_util::sync::CancellationToken;

use crate::acquisition::search::{CatalogMatchIndex, match_release_to_item_episodes};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::{
    TransferOutcome, is_probable_sample_filename, load_hygiene_policy, load_media_management_config,
};
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::discovery::{
    DiscoveredDownloadFiles, discover_output_files, match_bare_episode_in_folder,
    validate_output_path_safety,
};
use super::finalize::FinalizeImportedRequest;
use super::{
    CdhCycleSummary, external_ids_match, has_active_unpack_markers, is_seeding_finished,
    load_tracked_episodes_map,
};

/// Parameters for a path-scoped completed download scan (e.g., Unpackerr `DownloadedMoviesScan` /
/// `DownloadedEpisodesScan`).
#[derive(Debug, Clone)]
pub struct DownloadedPathScanRequest {
    pub scan_path: PathBuf,
    pub download_client_id: Option<String>,
    pub import_mode: ImportMode,
    pub media_types: Vec<MediaType>,
    pub library_id: Option<LibraryId>,
}

/// Resolves the concrete `ImportMode` for a path-scoped scan:
/// - Explicit `Move`, `Copy`, and `HardlinkOrCopy` are honored verbatim.
/// - `Auto` preserves seeding safety for torrent tracked downloads: `Move` is only allowed when
///   `can_move_torrent` is `true` (client removes completed downloads, seeding goal is met, and no
///   sibling tracked download shares the `external_id`); otherwise uses `HardlinkOrCopy` or `Copy`.
///   Usenet downloads and untracked extracted paths use `Move`.
pub(crate) fn resolve_path_scan_import_mode(
    requested: ImportMode,
    tracked_protocol: Option<DownloadProtocol>,
    can_move_torrent: bool,
    media_cfg: &MediaManagementConfig,
) -> ImportMode {
    match requested {
        ImportMode::Move => ImportMode::Move,
        ImportMode::Copy => ImportMode::Copy,
        ImportMode::HardlinkOrCopy => ImportMode::HardlinkOrCopy,
        ImportMode::Auto => match tracked_protocol {
            Some(DownloadProtocol::Torrent) if !can_move_torrent => {
                if media_cfg.use_hardlinks {
                    ImportMode::HardlinkOrCopy
                } else {
                    ImportMode::Copy
                }
            }
            _ => ImportMode::Move,
        },
    }
}

impl AcquisitionService {
    /// Scans a specific extracted/downloaded path (`scan_path`) and imports matching video files
    /// into scoped libraries.
    ///
    /// When `download_client_id` matches a non-terminal `tracked_downloads` row in scope, inherits
    /// its target/episode/client context and updates tracked download state atomically; otherwise
    /// performs scoped catalog matching against libraries allowed by `media_types` and `library_id`.
    pub async fn process_downloaded_path_scan(
        &self,
        req: DownloadedPathScanRequest,
        cancel: CancellationToken,
    ) -> Result<CdhCycleSummary, CoreError> {
        if cancel.is_cancelled() {
            return Err(CoreError::BadRequest(
                "Path-scoped CDH scan cancelled".into(),
            ));
        }

        let media_cfg = load_media_management_config(&self.config_store).await?;
        if media_cfg.read_only_mode {
            return Err(CoreError::Forbidden(
                "Read-Only Safe Mode is enabled; path-scoped download import is blocked".to_string(),
            ));
        }

        if !req.scan_path.is_absolute()
            || req
                .scan_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(CoreError::validation(
                "scan_path must be a clean absolute path without '..'",
                Some("scan_path"),
            ));
        }

        // Defense-in-depth safety + unpack marker checks outside DB write transactions.
        let safety_path = req.scan_path.clone();
        let safety_data_dir = self.data_dir.clone();
        let unpacking = tokio::task::spawn_blocking(move || {
            validate_output_path_safety(&safety_path, safety_data_dir.as_deref())?;
            Ok::<bool, CoreError>(has_active_unpack_markers(&safety_path))
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Path scan safety check panicked: {e}")))??;

        let mut summary = CdhCycleSummary::default();
        if unpacking {
            summary.errors.push(
                "Scan path still has active unpack or partial download markers; skipping import"
                    .to_string(),
            );
            return Ok(summary);
        }

        let mut disc = discover_output_files(req.scan_path.clone(), self.data_dir.clone()).await?;

        let hygiene = load_hygiene_policy(&self.config_store).await?;
        let compiled_hygiene = CompiledHygienePolicy::compile(&hygiene);
        let all_str: Vec<String> = disc
            .all_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let all_refs: Vec<&str> = all_str.iter().map(String::as_str).collect();
        match compiled_hygiene.inspect(&all_refs) {
            HygieneVerdict::Clean => {}
            HygieneVerdict::PackedArchiveOnly => {
                return Ok(summary);
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                summary.failed += 1;
                summary.errors.push(format!(
                    "Blocked by download hygiene policy: {reason} ({offending_file})"
                ));
                return Ok(summary);
            }
        }

        // Exclude 0-byte video files so truncated/empty placeholders are never imported.
        disc.video_files.retain(|(_, _, sz)| *sz > 0);
        if disc.video_files.is_empty() {
            return Ok(summary);
        }

        // Attempt to match a tracked download via `download_client_id`.
        // Include in-flight and completed/seeding states so Unpackerr/Arr v3 path scans never
        // race an active import or fall through to untracked `ImportMode::Move` on a seeding torrent.
        if let Some(ref ext_id) = req.download_client_id
            && let Some(matched) = self.find_tracked_download_by_external_id(ext_id, &req).await?
        {
            if matches!(
                matched.0.state.as_str(),
                "importing" | "imported_seeding" | "imported"
            ) {
                tracing::info!(
                    tracked_download_id = matched.0.id,
                    state = %matched.0.state,
                    external_id = %ext_id,
                    "Ignoring path-scoped scan for download already importing or imported"
                );
                return Ok(summary);
            }
            summary.tracked_checked += 1;
            return self
                .import_tracked_from_path_scan(
                    matched.0,
                    matched.1,
                    &req,
                    &disc,
                    &media_cfg,
                    &cancel,
                    summary,
                )
                .await;
        }

        // Untracked path-scoped import: match discovered video files against scoped targets.
        let effective_mode = resolve_path_scan_import_mode(req.import_mode, None, true, &media_cfg);
        self.import_untracked_from_path_scan(&req, &disc, effective_mode, &cancel, summary)
            .await
    }

    async fn find_tracked_download_by_external_id(
        &self,
        ext_id: &str,
        req: &DownloadedPathScanRequest,
    ) -> Result<Option<(tracked_downloads::Model, Option<download_clients::Model>)>, CoreError> {
        let needle = ext_id.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let active_rows = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.is_in([
                "queued",
                "downloading",
                "relocating",
                "importing",
                "imported_seeding",
                "imported",
                "needs_manual_import",
            ]))
            .filter(tracked_downloads::Column::ExternalId.is_not_null())
            .order_by_desc(tracked_downloads::Column::Id)
            .all(conn)
            .await?;
        if active_rows.is_empty() {
            return Ok(None);
        }
        let clients_by_id: HashMap<i64, download_clients::Model> =
            download_clients::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .map(|c| (c.id, c))
                .collect();

        let target_ids: Vec<i64> = active_rows
            .iter()
            .filter_map(|t| t.version_target_id)
            .collect();
        let mut target_lib_by_id: HashMap<i64, i64> = HashMap::new();
        for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
            for t in version_targets::Entity::find()
                .filter(version_targets::Column::Id.is_in(chunk.iter().copied()))
                .all(conn)
                .await?
            {
                target_lib_by_id.insert(t.id, t.library_id);
            }
        }
        let libs_by_id: HashMap<i64, libraries::Model> = libraries::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .map(|l| (l.id, l))
            .collect();

        for td in active_rows {
            let Some(ref td_ext) = td.external_id else {
                continue;
            };
            let client_opt = td.client_id.and_then(|cid| clients_by_id.get(&cid).cloned());
            let client_type = client_opt
                .as_ref()
                .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
            if !external_ids_match(client_type, needle, td_ext) {
                continue;
            }
            if req.library_id.is_some() || !req.media_types.is_empty() {
                let Some(tid) = td.version_target_id else {
                    continue;
                };
                let Some(&lib_id) = target_lib_by_id.get(&tid) else {
                    continue;
                };
                let Some(lib) = libs_by_id.get(&lib_id) else {
                    continue;
                };
                let lib_ok = req
                    .library_id
                    .is_none_or(|req_lib| req_lib.as_i64() == lib.id);
                let lib_mt = lib.media_type.parse::<MediaType>().ok();
                let mt_ok = req.media_types.is_empty()
                    || lib_mt.is_some_and(|mt| req.media_types.contains(&mt));
                if !lib_ok || !mt_ok {
                    continue;
                }
            }
            return Ok(Some((td, client_opt)));
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    async fn import_tracked_from_path_scan(
        &self,
        td: tracked_downloads::Model,
        client_row: Option<download_clients::Model>,
        req: &DownloadedPathScanRequest,
        disc: &DiscoveredDownloadFiles,
        media_cfg: &MediaManagementConfig,
        cancel: &CancellationToken,
        mut summary: CdhCycleSummary,
    ) -> Result<CdhCycleSummary, CoreError> {
        let Some(target_id_raw) = td.version_target_id else {
            summary.errors.push(format!(
                "Tracked download {} has no version target attached",
                td.id
            ));
            return Ok(summary);
        };

        // Enforce scope (library_id + media_types) against the tracked download's target.
        let (target_in_scope, td_eps, indexer_opt) = {
            let conn = self.db.read().conn();
            let Some(target) = version_targets::Entity::find_by_id(target_id_raw)
                .one(conn)
                .await?
            else {
                summary.errors.push(format!(
                    "Tracked download {} references missing target {}",
                    td.id, target_id_raw
                ));
                return Ok(summary);
            };
            let Some(lib) = libraries::Entity::find_by_id(target.library_id)
                .one(conn)
                .await?
            else {
                summary.errors.push(format!(
                    "Tracked download {} references missing library {}",
                    td.id, target.library_id
                ));
                return Ok(summary);
            };
            let lib_mt = lib.media_type.parse::<MediaType>().ok();
            let lib_ok = req
                .library_id
                .is_none_or(|req_lib| req_lib.as_i64() == lib.id);
            let mt_ok = req.media_types.is_empty()
                || lib_mt.is_some_and(|mt| req.media_types.contains(&mt));

            let td_eps = load_tracked_episodes_map(conn, std::slice::from_ref(&td))
                .await?
                .remove(&td.id)
                .unwrap_or_default();
            let indexer_opt = match td.indexer_id {
                Some(iid) => indexers::Entity::find_by_id(iid).one(conn).await?,
                None => None,
            };
            (lib_ok && mt_ok, td_eps, indexer_opt)
        };

        if !target_in_scope {
            summary.errors.push(format!(
                "Tracked download {} is outside requested scan scope",
                td.id
            ));
            return Ok(summary);
        }

        let cur_state = td
            .state
            .parse::<DownloadState>()
            .unwrap_or(DownloadState::Queued);
        let start_event = match cur_state {
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Relocating => {
                DownloadEvent::ImportStarted
            }
            DownloadState::NeedsManualImport => DownloadEvent::ManualImportStarted,
            _ => {
                return Ok(summary);
            }
        };
        let Ok(importing_state) = cur_state.transition(start_event) else {
            return Ok(summary);
        };

        let protocol = td
            .protocol
            .parse::<DownloadProtocol>()
            .unwrap_or(DownloadProtocol::Torrent);
        let auto_cfg: AutomationSettings = self
            .config_store
            .get_json(CONFIG_KEY_AUTOMATION)
            .await
            .ok()
            .flatten()
            .map(|(_, v)| v)
            .unwrap_or_default();

        // Best-effort live torrent status lookup (outside DB write TX) to check seeding status.
        let live_item: Option<QueueItem> = if protocol == DownloadProtocol::Torrent
            && let Some(ref c) = client_row
            && let Some(ref ext_id) = td.external_id
            && let Ok(adapter) = self.build_client_adapter(c)
            && let Ok(items) = adapter.list_queue().await
        {
            let client_type = c.client_type.parse::<DownloadClientType>().ok();
            items
                .into_iter()
                .find(|i| external_ids_match(client_type, &i.external_id, ext_id))
        } else {
            None
        };

        let seeding_done = live_item
            .as_ref()
            .is_some_and(|live| is_seeding_finished(live, &td_eps, &auto_cfg, indexer_opt.as_ref()));
        let remove_completed = client_row.as_ref().is_some_and(|c| c.remove_completed);
        let client_type = client_row
            .as_ref()
            .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
        let has_sibling = if protocol == DownloadProtocol::Torrent
            && remove_completed
            && seeding_done
            && let Some(ref c) = client_row
            && let Some(ref ext_id) = td.external_id
        {
            self.has_non_terminal_sibling_for_external_id(td.id, c.id, client_type, ext_id)
                .await
                .unwrap_or(true)
        } else {
            false
        };
        let can_move_torrent = remove_completed && seeding_done && !has_sibling;
        let effective_mode = resolve_path_scan_import_mode(
            req.import_mode,
            Some(protocol),
            can_move_torrent,
            media_cfg,
        );

        if !self
            .transition_simple(
                td.id,
                cur_state,
                importing_state,
                Some("Path-scoped import started"),
                None,
            )
            .await?
        {
            return Ok(summary);
        }

        let import_plan = match self.plan_import_files(&td, disc, &td_eps).await {
            Ok(p) => p,
            Err(reason) => {
                let clean = redact_urls_in_text(&reason);
                self.mark_needs_manual(td.id, importing_state, &clean, &mut summary)
                    .await?;
                summary.errors.push(clean);
                self.events.publish(DomainEvent::QueueUpdated);
                return Ok(summary);
            }
        };

        let target_id = VersionTargetId::new(target_id_raw);
        let mut import_errors = Vec::new();
        let mut imported_count = 0usize;
        let mut any_already_in_place = false;

        for (video_path, file_eps) in import_plan {
            if cancel.is_cancelled() {
                let _ = self
                    .mark_needs_manual(
                        td.id,
                        importing_state,
                        "Path-scoped import cancelled mid-transfer",
                        &mut summary,
                    )
                    .await;
                self.events.publish(DomainEvent::QueueUpdated);
                return Err(CoreError::BadRequest(
                    "Path-scoped CDH scan cancelled".into(),
                ));
            }
            match self
                .importer
                .import_file(ImportFileRequest {
                    source_path: video_path.clone(),
                    version_target_id: target_id,
                    episode_ids: file_eps.clone(),
                    mode: effective_mode,
                    replace_existing: true,
                    tracked_download_id: Some(TrackedDownloadId::new(td.id)),
                    source_title: Some(td.release_title.clone()),
                    protocol: Some(protocol),
                    indexer_name: td.indexer_name.clone(),
                    download_client_name: client_row.as_ref().map(|c| c.name.clone()),
                })
                .await
            {
                Ok(res) => {
                    imported_count += 1;
                    if res.transfer_outcome == TransferOutcome::AlreadyInPlace {
                        any_already_in_place = true;
                    }
                    let claim_keys: Vec<String> = file_eps
                        .iter()
                        .map(|eid| format!("target:{}:ep:{}", target_id.as_i64(), eid.as_i64()))
                        .collect();
                    self.heartbeat_and_release_claims(td.id, importing_state, claim_keys)
                        .await;
                }
                Err(err) => {
                    let name = video_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("file");
                    import_errors
                        .push(format!("{name}: {}", redact_urls_in_text(&err.to_string())));
                    self.heartbeat_and_release_claims(td.id, importing_state, Vec::new())
                        .await;
                }
            }
        }

        if !import_errors.is_empty() {
            let reason = format!(
                "Path-scoped import failed: {}",
                import_errors.join("; ")
            );
            self.mark_needs_manual(td.id, importing_state, &reason, &mut summary)
                .await?;
            summary.errors.extend(import_errors);
            self.events.publish(DomainEvent::QueueUpdated);
            return Ok(summary);
        }

        if self
            .finalize_imported_tracked_download(FinalizeImportedRequest {
                td: &td,
                importing_state,
                client_row: client_row.as_ref(),
                live_item: live_item.as_ref(),
                existing_adapter: None,
                seeding_eps: &td_eps,
                indexer_opt: indexer_opt.as_ref(),
                output_path: &req.scan_path,
                any_already_in_place,
                auto_cfg: &auto_cfg,
                status_prefix: "Imported via path scan",
            })
            .await?
        {
            summary.imported += imported_count;
        }
        self.events.publish(DomainEvent::QueueUpdated);
        Ok(summary)
    }

    async fn import_untracked_from_path_scan(
        &self,
        req: &DownloadedPathScanRequest,
        disc: &DiscoveredDownloadFiles,
        effective_mode: ImportMode,
        cancel: &CancellationToken,
        mut summary: CdhCycleSummary,
    ) -> Result<CdhCycleSummary, CoreError> {
        // Load scoped libraries, targets, items, and aliases on ReadDb.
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
                            .is_some_and(|(my, py)| (my - py).abs() <= 1)
                });
            let first = compatible.next()?;
            // Refuse to guess when multiple distinct catalog items match equally well.
            if compatible.next().is_some() {
                return None;
            }
            Some(first)
        };

        let non_sample_count = disc
            .video_files
            .iter()
            .filter(|(p, _, _)| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_none_or(|n| !is_probable_sample_filename(n))
            })
            .count();

        // Deduplicate per (target_id, episode_ids) keeping the largest video file so samples or
        // duplicate copies never overwrite the main release.
        let mut best_plan: BTreeMap<(i64, Vec<EpisodeId>), (PathBuf, u64, String)> = BTreeMap::new();

        for (video_path, parent_dir, size_bytes) in &disc.video_files {
            let file_name = video_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if non_sample_count > 0 && is_probable_sample_filename(file_name) {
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
    use super::*;

    #[test]
    fn resolve_path_scan_import_mode_protects_seeding_torrents_and_honors_explicit_overrides() {
        let mut cfg = MediaManagementConfig::preset_trash();
        cfg.use_hardlinks = true;

        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Move, Some(DownloadProtocol::Torrent), false, &cfg),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Copy, Some(DownloadProtocol::Usenet), true, &cfg),
            ImportMode::Copy
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, Some(DownloadProtocol::Torrent), false, &cfg),
            ImportMode::HardlinkOrCopy
        );
        cfg.use_hardlinks = false;
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, Some(DownloadProtocol::Torrent), false, &cfg),
            ImportMode::Copy
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, Some(DownloadProtocol::Torrent), true, &cfg),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, Some(DownloadProtocol::Usenet), false, &cfg),
            ImportMode::Move
        );
        assert_eq!(
            resolve_path_scan_import_mode(ImportMode::Auto, None, true, &cfg),
            ImportMode::Move
        );
    }

    #[test]
    fn probable_sample_filename_detection_matches_common_scene_samples() {
        assert!(is_probable_sample_filename("Movie.2025.1080p.SAMPLE.mkv"));
        assert!(is_probable_sample_filename("movie-sample.mkv"));
        assert!(is_probable_sample_filename("sample.mkv"));
        assert!(!is_probable_sample_filename("Movie.2025.1080p.WEB-DL.mkv"));
        assert!(!is_probable_sample_filename("The.Sample.Movie.2025.mkv"));
    }
}
