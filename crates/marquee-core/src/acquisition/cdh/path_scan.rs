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

use chrono::Utc;
use marquee_db::entities::{
    download_clients, episodes, indexers, libraries, media_aliases, media_items, tracked_downloads,
    version_targets,
};
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::{
    extract_bare_episode_number, extract_season_from_folder, parse_release_name,
};
use marquee_domain::{
    DownloadClientType, DownloadEvent, DownloadProtocol, DownloadState, EpisodeId, LibraryId,
    MediaType, TrackedDownloadId, VersionTargetId,
};
use marquee_integrations::downloads::QueueItem;
use marquee_integrations::http::redact_urls_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::acquisition::search::{match_release_to_item_episodes, normalized_title_variants};
use crate::acquisition::{AcquisitionService, SQL_IN_CHUNK_SIZE};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::importer::{ImportFileRequest, ImportMode};
use crate::media_fs::{
    OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, TransferOutcome, load_hygiene_policy,
    load_media_management_config,
};
use crate::outbox::OutboxEventInput;
use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};

use super::discovery::{
    DiscoveredDownloadFiles, discover_output_files, validate_output_path_safety,
};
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
/// - `Auto` preserves seeding safety for active torrent tracked downloads (`HardlinkOrCopy` when
///   `use_hardlinks` is enabled, else `Copy`), and uses `Move` for Usenet downloads, confirmed
///   finished torrents, or untracked extracted paths (such as standalone Unpackerr output folders).
pub(crate) fn resolve_path_scan_import_mode(
    requested: ImportMode,
    tracked_protocol: Option<DownloadProtocol>,
    torrent_seeding_finished: bool,
    media_cfg: &MediaManagementConfig,
) -> ImportMode {
    match requested {
        ImportMode::Move => ImportMode::Move,
        ImportMode::Copy => ImportMode::Copy,
        ImportMode::HardlinkOrCopy => ImportMode::HardlinkOrCopy,
        ImportMode::Auto => match tracked_protocol {
            Some(DownloadProtocol::Torrent) if !torrent_seeding_finished => {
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

fn is_probable_sample_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&lower);
    stem == "sample"
        || stem.ends_with(".sample")
        || stem.ends_with("-sample")
        || stem.ends_with("_sample")
        || stem.ends_with(" sample")
        || stem.starts_with("sample.")
        || stem.starts_with("sample-")
        || stem.starts_with("sample_")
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

        // Attempt to match an active tracked download via `download_client_id` (external hash/ID).
        if let Some(ref ext_id) = req.download_client_id
            && let Some(matched) = self.find_tracked_download_by_external_id(ext_id).await?
        {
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
    ) -> Result<Option<(tracked_downloads::Model, Option<download_clients::Model>)>, CoreError> {
        let needle = ext_id.trim();
        if needle.is_empty() {
            return Ok(None);
        }
        let conn = self.db.read().conn();
        let active_rows = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.is_not_in(["imported", "failed", "removed"]))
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

        for td in active_rows {
            let Some(ref td_ext) = td.external_id else {
                continue;
            };
            let client_opt = td.client_id.and_then(|cid| clients_by_id.get(&cid).cloned());
            let client_type = client_opt
                .as_ref()
                .and_then(|c| c.client_type.parse::<DownloadClientType>().ok());
            if external_ids_match(client_type, needle, td_ext) {
                return Ok(Some((td, client_opt)));
            }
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
        let effective_mode =
            resolve_path_scan_import_mode(req.import_mode, Some(protocol), seeding_done, media_cfg);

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

        let live_status = live_item
            .as_ref()
            .map(|i| i.status.to_ascii_lowercase())
            .unwrap_or_default();
        let remove_completed = client_row.as_ref().is_some_and(|c| c.remove_completed);
        let (event, msg) = if any_already_in_place {
            (
                DownloadEvent::ImportSucceededFinal,
                "Imported via path scan (already in place)",
            )
        } else if protocol == DownloadProtocol::Torrent
            && remove_completed
            && matches!(live_status.as_str(), "seeding" | "completed")
            && !seeding_done
        {
            (
                DownloadEvent::ImportSucceededSeeding,
                "Imported via path scan; seeding in torrent client",
            )
        } else {
            (
                DownloadEvent::ImportSucceededFinal,
                "Imported via path scan",
            )
        };

        let cross_seed_event = if protocol == DownloadProtocol::Torrent
            && let Some(ref ext_id) = td.external_id
            && !ext_id.trim().is_empty()
            && auto_cfg
                .cross_seed_webhook_url
                .as_deref()
                .map(str::trim)
                .is_some_and(|u| !u.is_empty())
        {
            Some(OutboxEventInput {
                topic: OUTBOX_TOPIC_CROSS_SEED_WEBHOOK.to_string(),
                dedup_key: Some(format!("cross_seed:{}:{}", td.id, ext_id.trim())),
                payload: json!({
                    "info_hash": ext_id.trim(),
                    "path": req.scan_path.to_string_lossy().to_string(),
                }),
            })
        } else {
            None
        };

        if let Ok(final_state) = importing_state.transition(event)
            && self
                .transition_simple_with_outbox(
                    td.id,
                    importing_state,
                    final_state,
                    Some(msg),
                    Some(Utc::now()),
                    cross_seed_event,
                )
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
        let (targets_by_item, items_by_id, alias_map, episodes_by_item) = {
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

            let mut items_by_id: HashMap<i64, media_items::Model> = HashMap::new();
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for item in media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    items_by_id.insert(item.id, item);
                }
            }

            let mut alias_map: HashMap<String, Vec<i64>> = HashMap::new();
            for item in items_by_id.values() {
                for norm in normalized_title_variants(&item.title) {
                    alias_map.entry(norm).or_default().push(item.id);
                }
            }
            for chunk in item_ids.chunks(SQL_IN_CHUNK_SIZE) {
                for alias in media_aliases::Entity::find()
                    .filter(media_aliases::Column::MediaItemId.is_in(chunk.iter().copied()))
                    .all(conn)
                    .await?
                {
                    for norm in normalized_title_variants(&alias.alias) {
                        alias_map.entry(norm).or_default().push(alias.media_item_id);
                    }
                }
            }

            let episodic_ids: Vec<i64> = items_by_id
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

            (targets_by_item, items_by_id, alias_map, episodes_by_item)
        };

        let scan_dir_name = req
            .scan_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string);

        let match_item_for_parsed = |parsed: &marquee_domain::parser::ParsedRelease| -> Option<&media_items::Model> {
            for key in normalized_title_variants(&parsed.title) {
                if let Some(ids) = alias_map.get(&key) {
                    let best = ids
                        .iter()
                        .filter_map(|id| items_by_id.get(id))
                        .find(|m| {
                            parsed.year.is_none()
                                || m.year.is_none()
                                || m.year
                                    .zip(parsed.year)
                                    .is_some_and(|(my, py)| (my - py).abs() <= 1)
                        })
                        .or_else(|| ids.first().and_then(|id| items_by_id.get(id)));
                    if best.is_some() {
                        return best;
                    }
                }
            }
            None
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
                    && let Some(folder_season) = extract_season_from_folder(dir_name)
                    && let Some(bare_ep) = extract_bare_episode_number(file_name)
                {
                    let mut scene_set = BTreeSet::new();
                    for ep in item_eps {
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
                        for ep in item_eps {
                            if ep.season_number == folder_season && ep.episode_number == bare_ep {
                                canonical_set.insert(ep.id);
                            }
                        }
                        eps = canonical_set.into_iter().map(EpisodeId::new).collect();
                    }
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
