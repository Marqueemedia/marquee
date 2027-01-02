//! Read-only (`ReadDb`) retention dry-run simulator, 5 fail-closed safety gates, and history.
//!
//! Owns `preview_rule`, `list_history`, and `list_watch_sync_status` on [`RetentionService`].
//! Invariants: strictly read-only (zero DB writes); executes all filesystem root-mount and Unix
//! `nlink` probes inside `tokio::task::spawn_blocking`; fails closed with 0 candidates if watch
//! sync is stale or any target root folder is unmounted / read-only.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{
    media_external_ids, media_files, media_items, media_watch_state, media_watch_sync_cursors,
    retention_history, root_folders, tracked_downloads, version_target_tags, version_targets,
};
use marquee_domain::{
    LibraryId, MediaItemId, QualityProfileId, RetentionMatchedCandidate, RetentionSafetyLimits,
    RetentionTargetSnapshot, TagId, UserId, VersionTargetId, evaluate_rule_candidates,
};
use marquee_integrations::media_servers::media_server_capabilities;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::media_fs::{load_media_management_config, probe_disk_usage};

use super::RetentionService;

const DEFAULT_HISTORY_LIMIT: u64 = 100;
const MAX_HISTORY_LIMIT: u64 = 250;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SafetyGateStatus {
    pub gate: String,
    pub passed: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPreviewReport {
    pub rule_id: i64,
    pub rule_name: String,
    pub gates: Vec<SafetyGateStatus>,
    pub halted_reason: Option<String>,
    pub candidates: Vec<RetentionMatchedCandidate>,
    pub skipped_active_stream: usize,
    pub skipped_in_progress: usize,
    pub skipped_seeding_protected: usize,
    pub skipped_hardlink_zero_reclaim: usize,
    pub total_reclaimable_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionHistoryView {
    pub id: i64,
    pub rule_id: Option<i64>,
    pub rule_name: String,
    pub media_item_id: Option<MediaItemId>,
    pub title: String,
    pub media_type: String,
    pub action_kind: String,
    pub freed_bytes: i64,
    pub files_recycled: i32,
    pub details_json: String,
    pub executed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchSyncCursorView {
    pub source_key: String,
    pub last_history_epoch: Option<i64>,
    pub last_full_reconcile_at: Option<DateTime<Utc>>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_sync_ok: bool,
    pub last_error: Option<String>,
}

#[cfg(unix)]
fn file_nlink(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.nlink()
}

#[cfg(not(unix))]
fn file_nlink(_meta: &std::fs::Metadata) -> u64 {
    1
}

impl RetentionService {
    /// Lists recent retention execution history. Strictly `ReadDb`.
    pub async fn list_history(&self, limit: u64) -> Result<Vec<RetentionHistoryView>, CoreError> {
        let cap = limit.clamp(1, MAX_HISTORY_LIMIT);
        let rows = retention_history::Entity::find()
            .order_by_desc(retention_history::Column::ExecutedAt)
            .order_by_desc(retention_history::Column::Id)
            .limit(if limit == 0 {
                DEFAULT_HISTORY_LIMIT
            } else {
                cap
            })
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| RetentionHistoryView {
                id: r.id,
                rule_id: r.rule_id,
                rule_name: r.rule_name,
                media_item_id: r.media_item_id.map(MediaItemId::new),
                title: r.title,
                media_type: r.media_type,
                action_kind: r.action_kind,
                freed_bytes: r.freed_bytes,
                files_recycled: r.files_recycled,
                details_json: r.details_json,
                executed_at: r.executed_at.to_utc(),
            })
            .collect())
    }

    /// Lists per-server watch-activity sync cursors and health status. Strictly `ReadDb`.
    pub async fn list_watch_sync_status(&self) -> Result<Vec<WatchSyncCursorView>, CoreError> {
        let rows = media_watch_sync_cursors::Entity::find()
            .order_by_asc(media_watch_sync_cursors::Column::SourceKey)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| WatchSyncCursorView {
                source_key: r.source_key,
                last_history_epoch: r.last_history_epoch,
                last_full_reconcile_at: r.last_full_reconcile_at.map(|d| d.to_utc()),
                last_sync_at: r.last_sync_at.map(|d| d.to_utc()),
                last_sync_ok: r.last_sync_ok,
                last_error: r.last_error,
            })
            .collect())
    }

    /// Evaluates a retention rule read-only against the 5 fail-closed safety gates.
    pub async fn preview_rule(&self, rule_id: i64) -> Result<RetentionPreviewReport, CoreError> {
        let rule_view = self.get_rule(rule_id).await?;
        let rule = &rule_view.rule;
        let limits = RetentionSafetyLimits::default();
        let now = Utc::now();
        let mut gates = Vec::with_capacity(5);

        // Gate 1: Watch-sync freshness (when rule references watch predicates).
        let enabled_servers = self.media_servers.enabled_clients().await?;
        let watch_server_ids: Vec<i64> = enabled_servers
            .iter()
            .filter(|(_, st, _, _)| media_server_capabilities(*st).supports_watch_activity)
            .map(|(id, _, _, _)| *id)
            .collect();

        let mut watch_gate_ok = true;
        let mut watch_gate_detail = None;
        if rule.conditions.uses_watch_predicates() {
            if watch_server_ids.is_empty() {
                watch_gate_ok = false;
                watch_gate_detail =
                    Some("No enabled media server supports watch-activity sync".to_string());
            } else {
                let cursors: HashMap<String, media_watch_sync_cursors::Model> =
                    media_watch_sync_cursors::Entity::find()
                        .all(self.db.read().conn())
                        .await?
                        .into_iter()
                        .map(|c| (c.source_key.clone(), c))
                        .collect();
                let max_age = Duration::hours(limits.max_watch_sync_staleness_hours);
                for sid in &watch_server_ids {
                    let key = format!("server:{sid}");
                    match cursors.get(&key) {
                        Some(c)
                            if c.last_sync_ok
                                && c.last_sync_at
                                    .is_some_and(|t| now - t.to_utc() <= max_age) => {}
                        Some(c) if !c.last_sync_ok => {
                            watch_gate_ok = false;
                            watch_gate_detail = Some(format!(
                                "Server {sid} last watch sync failed: {}",
                                c.last_error.as_deref().unwrap_or("unknown error")
                            ));
                            break;
                        }
                        _ => {
                            watch_gate_ok = false;
                            watch_gate_detail = Some(format!(
                                "Server {sid} has no healthy watch sync within {}h",
                                limits.max_watch_sync_staleness_hours
                            ));
                            break;
                        }
                    }
                }
            }
        }
        gates.push(SafetyGateStatus {
            gate: "watch_sync_freshness".to_string(),
            passed: watch_gate_ok,
            detail: watch_gate_detail.clone(),
        });

        // Build target list upfront so Gate 2 knows which root folders hold media files.
        let conn = self.db.read().conn();
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::FileCount.gt(0))
            .all(conn)
            .await?;
        let populated_root_ids: HashSet<i64> =
            targets.iter().map(|t| t.root_folder_id).collect();

        // Gate 2: Read-Only Safe Mode, canonical non-empty root-folder mount probe, and free bytes.
        let mm_cfg = load_media_management_config(&self.config_store).await?;
        let all_roots = root_folders::Entity::find().all(conn).await?;
        let root_paths: HashMap<i64, String> =
            all_roots.iter().map(|r| (r.id, r.path.clone())).collect();
        let scoped_roots: Vec<(PathBuf, bool)> = all_roots
            .iter()
            .filter(|r| {
                rule.scope.library_ids.is_empty()
                    || rule.scope.library_ids.contains(&LibraryId::new(r.library_id))
            })
            .map(|r| (PathBuf::from(&r.path), populated_root_ids.contains(&r.id)))
            .collect();
        let (mount_ok, mount_detail, min_free_bytes) = if mm_cfg.read_only_mode {
            (
                false,
                Some("Read-Only Safe Mode is enabled".to_string()),
                None,
            )
        } else {
            tokio::task::spawn_blocking(move || {
                let mut min_free: Option<u64> = None;
                for (p, has_files) in scoped_roots {
                    if !p.exists() || !p.is_dir() {
                        return (
                            false,
                            Some(format!("Root folder unavailable: {}", p.display())),
                            None,
                        );
                    }
                    let Ok(canon) = std::fs::canonicalize(&p) else {
                        return (
                            false,
                            Some(format!("Root folder cannot be canonicalized: {}", p.display())),
                            None,
                        );
                    };
                    let Ok(mut entries) = std::fs::read_dir(&canon) else {
                        return (
                            false,
                            Some(format!("Root folder unreadable: {}", p.display())),
                            None,
                        );
                    };
                    if has_files && entries.next().is_none() {
                        return (
                            false,
                            Some(format!(
                                "Root folder appears empty / unmounted: {}",
                                p.display()
                            )),
                            None,
                        );
                    }
                    if let Some(usage) = probe_disk_usage(&canon) {
                        min_free = Some(
                            min_free.map_or(usage.available_bytes, |prev| prev.min(usage.available_bytes)),
                        );
                    }
                }
                (true, None, min_free)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?
        };
        gates.push(SafetyGateStatus {
            gate: "root_mount_and_writable".to_string(),
            passed: mount_ok,
            detail: mount_detail.clone(),
        });

        if !watch_gate_ok || !mount_ok {
            let reason = watch_gate_detail.or(mount_detail);
            return Ok(RetentionPreviewReport {
                rule_id: rule_view.id,
                rule_name: rule_view.name,
                gates,
                halted_reason: reason,
                candidates: Vec::new(),
                skipped_active_stream: 0,
                skipped_in_progress: 0,
                skipped_seeding_protected: 0,
                skipped_hardlink_zero_reclaim: 0,
                total_reclaimable_bytes: 0,
            });
        }

        // Gate 3: Fail-closed active sessions + 30-day in_progress watch state.
        let mut active_keys: HashSet<(String, String)> = HashSet::new();
        let mut sessions_err: Option<String> = None;
        for (sid, st, _, client) in enabled_servers {
            if !media_server_capabilities(st).supports_watch_activity {
                continue;
            }
            match client.fetch_active_sessions().await {
                Ok(sessions) => {
                    for s in sessions {
                        if let Some(id) = s.tmdb_id {
                            let p = if s.media_type == "movie" {
                                "tmdb_movie"
                            } else {
                                "tmdb_tv"
                            };
                            active_keys.insert((p.to_string(), id.to_string()));
                        }
                        if let Some(id) = s.tvdb_id {
                            active_keys.insert(("tvdb".to_string(), id.to_string()));
                        }
                        if let Some(iid) = s.imdb_id {
                            active_keys.insert(("imdb".to_string(), iid));
                        }
                    }
                }
                Err(err) => {
                    sessions_err = Some(format!(
                        "Server {sid} active-sessions check failed: {}",
                        marquee_integrations::http::redact_secrets_in_text(&err.to_string())
                    ));
                    break;
                }
            }
        }
        if let Some(err_msg) = sessions_err {
            gates.push(SafetyGateStatus {
                gate: "active_stream_and_in_progress".to_string(),
                passed: false,
                detail: Some(err_msg.clone()),
            });
            return Ok(RetentionPreviewReport {
                rule_id: rule_view.id,
                rule_name: rule_view.name,
                gates,
                halted_reason: Some(err_msg),
                candidates: Vec::new(),
                skipped_active_stream: 0,
                skipped_in_progress: 0,
                skipped_seeding_protected: 0,
                skipped_hardlink_zero_reclaim: 0,
                total_reclaimable_bytes: 0,
            });
        }
        let mut streaming_media_ids: HashSet<i64> = HashSet::new();
        if !active_keys.is_empty() {
            let ext_ids: Vec<String> = active_keys
                .iter()
                .map(|(_, id)| id.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            for chunk in ext_ids.chunks(400) {
                let rows = media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                for r in rows {
                    if active_keys.contains(&(r.provider, r.external_id)) {
                        streaming_media_ids.insert(r.media_item_id);
                    }
                }
            }
        }
        gates.push(SafetyGateStatus {
            gate: "active_stream_and_in_progress".to_string(),
            passed: true,
            detail: None,
        });

        let total_library_targets = targets.len();
        let target_ids: Vec<i64> = targets.iter().map(|t| t.id).collect();
        let media_ids: Vec<i64> = targets
            .iter()
            .map(|t| t.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let items_by_id: HashMap<i64, media_items::Model> = if media_ids.is_empty() {
            HashMap::new()
        } else {
            let mut m = HashMap::new();
            for chunk in media_ids.chunks(400) {
                for row in media_items::Entity::find()
                    .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?
                {
                    m.insert(row.id, row);
                }
            }
            m
        };

        let mut tags_by_target: HashMap<i64, Vec<TagId>> = HashMap::new();
        for chunk in target_ids.chunks(400) {
            for t in version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                tags_by_target
                    .entry(t.version_target_id)
                    .or_default()
                    .push(TagId::new(t.tag_id));
            }
        }

        // Gate 4: Active seeding torrents & Unix hardlink reclaimable byte calculation.
        let seeding_targets: HashSet<i64> = tracked_downloads::Entity::find()
            .filter(tracked_downloads::Column::State.eq("imported_seeding"))
            .all(conn)
            .await?
            .into_iter()
            .filter_map(|td| td.version_target_id)
            .collect();

        let mut file_paths_by_target: HashMap<i64, Vec<(PathBuf, PathBuf, String, u64)>> =
            HashMap::new();
        for chunk in target_ids.chunks(400) {
            for mf in media_files::Entity::find()
                .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                let Some(tgt) = targets.iter().find(|t| t.id == mf.version_target_id) else {
                    continue;
                };
                if let Some(root) = root_paths.get(&tgt.root_folder_id) {
                    let target_dir = PathBuf::from(root).join(&tgt.folder_path);
                    file_paths_by_target
                        .entry(mf.version_target_id)
                        .or_default()
                        .push((
                            target_dir.clone(),
                            target_dir.join(&mf.relative_path),
                            mf.relative_path,
                            mf.size_bytes.max(0) as u64,
                        ));
                }
            }
        }

        let (reclaim_by_target, hardlinked_by_target) =
            tokio::task::spawn_blocking(move || {
                let mut reclaim: HashMap<i64, u64> = HashMap::new();
                let mut has_hl: HashSet<i64> = HashSet::new();
                for (tid, files) in file_paths_by_target {
                    let mut sum = 0u64;
                    for (target_dir, joined_path, _rel, size) in files {
                        let resolved = if std::fs::symlink_metadata(&target_dir)
                            .is_ok_and(|m| m.is_file())
                        {
                            target_dir
                        } else {
                            joined_path
                        };
                        match std::fs::metadata(&resolved) {
                            Ok(meta) if file_nlink(&meta) > 1 => {
                                has_hl.insert(tid);
                            }
                            Ok(_) => sum = sum.saturating_add(size),
                            Err(_) => sum = sum.saturating_add(size),
                        }
                    }
                    reclaim.insert(tid, sum);
                }
                (reclaim, has_hl)
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e)))?;
        gates.push(SafetyGateStatus {
            gate: "seeding_and_hardlink_guard".to_string(),
            passed: true,
            detail: None,
        });

        // Watch state aggregation per media_item_id.
        let mut total_plays_map: HashMap<i64, i32> = HashMap::new();
        let mut last_watched_map: HashMap<i64, DateTime<Utc>> = HashMap::new();
        let mut watched_users_map: HashMap<i64, Vec<UserId>> = HashMap::new();
        let mut watched_eps_map: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut in_progress_media: HashSet<i64> = HashSet::new();
        let in_prog_cutoff = now - Duration::days(limits.in_progress_guard_days);
        for chunk in media_ids.chunks(400) {
            for ws in media_watch_state::Entity::find()
                .filter(media_watch_state::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?
            {
                *total_plays_map.entry(ws.media_item_id).or_insert(0) += ws.play_count.max(0);
                if ws.play_count > 0
                    && let Some(eid) = ws.episode_id
                {
                    watched_eps_map
                        .entry(ws.media_item_id)
                        .or_default()
                        .insert(eid);
                }
                if let Some(lw) = ws.last_watched_at {
                    let utc = lw.to_utc();
                    last_watched_map
                        .entry(ws.media_item_id)
                        .and_modify(|prev| {
                            if utc > *prev {
                                *prev = utc;
                            }
                        })
                        .or_insert(utc);
                }
                if ws.play_count > 0
                    && let Some(ref uid_s) = ws.user_id
                    && let Ok(uid) = uid_s.parse::<UserId>()
                {
                    let list = watched_users_map.entry(ws.media_item_id).or_default();
                    if !list.contains(&uid) {
                        list.push(uid);
                    }
                }
                if ws.in_progress && ws.updated_at.to_utc() >= in_prog_cutoff {
                    in_progress_media.insert(ws.media_item_id);
                }
            }
        }

        // Cross-sidecar lookups via injected read-only traits.
        let keep_tag_id = self.find_keep_tag_id().await?.map(TagId::new);
        let typed_mids: Vec<MediaItemId> = media_ids.iter().copied().map(MediaItemId::new).collect();
        let typed_tids: Vec<VersionTargetId> =
            target_ids.iter().copied().map(VersionTargetId::new).collect();
        let watchlisted = match self.watchlist_lookup {
            Some(ref wl) => wl.watchlisted_media_item_ids(&typed_mids).await?,
            None => HashSet::new(),
        };
        let provenance = match self.request_provenance {
            Some(ref rp) => rp.request_provenance_for_targets(&typed_tids).await?,
            None => HashMap::new(),
        };

        let mut snapshots = Vec::with_capacity(targets.len());
        for t in targets {
            let Some(item) = items_by_id.get(&t.media_item_id) else {
                continue;
            };
            let t_tags = tags_by_target.remove(&t.id).unwrap_or_default();
            // Always exclude targets carrying the "keep" tag so Keep Permanently stays sticky.
            if keep_tag_id.is_some_and(|kid| t_tags.contains(&kid)) {
                continue;
            }
            let size_bytes = t.total_size_bytes.max(0) as u64;
            let is_hl_seed =
                seeding_targets.contains(&t.id) && hardlinked_by_target.contains(&t.id);
            let reclaimable = reclaim_by_target.get(&t.id).copied().unwrap_or(size_bytes);
            let req_users = provenance
                .get(&VersionTargetId::new(t.id))
                .map(|p| p.requester_user_ids.clone())
                .unwrap_or_default();
            let watched_ep_count = watched_eps_map
                .get(&t.media_item_id)
                .map(|s| s.len() as i32)
                .unwrap_or(0);
            snapshots.push(RetentionTargetSnapshot {
                version_target_id: VersionTargetId::new(t.id),
                media_item_id: MediaItemId::new(t.media_item_id),
                library_id: LibraryId::new(t.library_id),
                media_type: item.media_type.clone(),
                quality_profile_id: t.quality_profile_id.map(QualityProfileId::new),
                tag_ids: t_tags,
                title: item.title.clone(),
                size_bytes,
                reclaimable_bytes: reclaimable,
                is_hardlinked_seeding: is_hl_seed,
                is_actively_streaming: streaming_media_ids.contains(&t.media_item_id),
                has_recent_in_progress: in_progress_media.contains(&t.media_item_id),
                total_plays: total_plays_map.get(&t.media_item_id).copied().unwrap_or(0),
                last_watched_at_epoch: last_watched_map
                    .get(&t.media_item_id)
                    .map(|d| d.timestamp()),
                watched_by_user_ids: watched_users_map
                    .remove(&t.media_item_id)
                    .unwrap_or_default(),
                requester_user_ids: req_users,
                on_any_watchlist: watchlisted.contains(&MediaItemId::new(t.media_item_id)),
                imported_at_epoch: Some(t.created_at.to_utc().timestamp()),
                released_at_epoch: item.year.and_then(|y| {
                    chrono::NaiveDate::from_ymd_opt(y, 1, 1)
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|dt| dt.and_utc().timestamp())
                }),
                imdb_rating: item.imdb_rating,
                series_ended: item.status.eq_ignore_ascii_case("ended"),
                watched_some_incomplete: watched_ep_count > 0
                    && watched_ep_count < t.available_episode_count,
            });
        }

        // Gate 5: Blast-radius circuit breaker inside domain evaluator.
        let eval = evaluate_rule_candidates(
            rule,
            &snapshots,
            total_library_targets,
            min_free_bytes,
            now.timestamp(),
            limits,
        );
        gates.push(SafetyGateStatus {
            gate: "blast_radius_circuit_breaker".to_string(),
            passed: eval.halted_reason.is_none(),
            detail: eval.halted_reason.clone(),
        });

        Ok(RetentionPreviewReport {
            rule_id: rule_view.id,
            rule_name: rule_view.name,
            gates,
            halted_reason: eval.halted_reason,
            candidates: eval.candidates,
            skipped_active_stream: eval.skipped_active_stream,
            skipped_in_progress: eval.skipped_in_progress,
            skipped_seeding_protected: eval.skipped_seeding_protected,
            skipped_hardlink_zero_reclaim: eval.skipped_hardlink_zero_reclaim,
            total_reclaimable_bytes: eval.total_reclaimable_bytes,
        })
    }
}
