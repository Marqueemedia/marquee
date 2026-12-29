//! Activity history queries, queue status aggregation, and mark-failed mutations.
//!
//! Owns paginated `activity_history` filtering, queue health summary (`queue_status`), and
//! `mark_tracked_download_failed` / `mark_history_failed` on `AcquisitionService`.
//! Delegates blocklist CRUD to `history::blocklist` and episode join-table helpers to
//! `history::episodes`. Does *not* own live client queue removal (`acquisition::cdh::queue`).
//! Invariants: read queries use `ReadDb`; case-insensitive download ID matching stays
//! SQLite/PostgreSQL portable; `mark_tracked_download_failed` locks rows and rejects imported rows.

mod blocklist;
pub(crate) mod episodes;

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, activity_history_episodes, download_blocklist,
    download_clients, media_items, tracked_downloads, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadProtocol, DownloadState, EpisodeId,
    MediaItemId, MediaType, TrackedDownloadId, VersionTargetId,
};
use sea_orm::sea_query::{Expr, ExprTrait, Func, JoinType, Order, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::json;

use crate::error::CoreError;

use super::AcquisitionService;
use super::types::{
    ActivityHistoryFilter, ActivityHistorySortKey, ActivityHistoryView, MarkFailedResult,
    QueueStatusView,
};
use crate::read_models::SortDirection;
use super::validation::{SQL_IN_CHUNK_SIZE, model_to_history_view};
pub(in crate::acquisition) use blocklist::{BlocklistMatcher, find_existing_blocklist_id_tx};
use episodes::{
    load_activity_history_episode_ids_tx, load_activity_history_episodes_map,
    load_tracked_download_episode_ids_tx, record_activity_history_episodes_tx,
    record_blocklist_episodes_tx,
};

impl AcquisitionService {
    pub async fn get_activity_history_entry(
        &self,
        id: ActivityHistoryId,
    ) -> Result<Option<ActivityHistoryView>, CoreError> {
        let conn = self.db.read().conn();
        let Some(row) = activity_history::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let mut view = model_to_history_view(row);
        if let Some(eps) = load_activity_history_episodes_map(conn, &[view.id.as_i64()])
            .await?
            .remove(&view.id.as_i64())
            && !eps.is_empty()
        {
            view.episode_ids = eps;
        }
        Ok(Some(view))
    }

    pub async fn list_activity_history(
        &self,
        filter: ActivityHistoryFilter,
        page: PageRequest,
    ) -> Result<Paginated<ActivityHistoryView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();
        if let Some(mid) = filter.media_item_id {
            cond = cond.add(activity_history::Column::MediaItemId.eq(mid.as_i64()));
        }
        if let Some(tid) = filter.version_target_id {
            cond = cond.add(activity_history::Column::VersionTargetId.eq(tid.as_i64()));
        }
        // Combine episode_id and episode_ids (short-circuiting on explicit empty episode_ids).
        if filter.episode_id.is_none()
            && filter
                .episode_ids
                .as_ref()
                .is_some_and(Vec::is_empty)
        {
            return Ok(Paginated::new(Vec::new(), norm, 0));
        }
        let mut combined_ep_ids: Vec<i64> = Vec::new();
        if let Some(ep_id) = filter.episode_id {
            combined_ep_ids.push(ep_id.as_i64());
        }
        if let Some(ref eids) = filter.episode_ids {
            combined_ep_ids.extend(eids.iter().map(|e| e.as_i64()));
        }
        combined_ep_ids.sort_unstable();
        combined_ep_ids.dedup();
        if !combined_ep_ids.is_empty() {
            if combined_ep_ids.len() <= 400 {
                let ep_sub = Query::select()
                    .column(activity_history_episodes::Column::ActivityHistoryId)
                    .from(activity_history_episodes::Entity)
                    .and_where(
                        activity_history_episodes::Column::EpisodeId
                            .is_in(combined_ep_ids.clone()),
                    )
                    .to_owned();
                cond = cond.add(
                    Condition::any()
                        .add(activity_history::Column::EpisodeId.is_in(combined_ep_ids))
                        .add(activity_history::Column::Id.in_subquery(ep_sub)),
                );
            } else {
                // Pre-resolve matching history IDs in separate chunked queries so bind count
                // stays well under SQLite's 999-parameter cap even for huge episode lists.
                let mut matched_hids: HashSet<i64> = HashSet::new();
                for chunk in combined_ep_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    let c = chunk.to_vec();
                    let direct: Vec<i64> = activity_history::Entity::find()
                        .select_only()
                        .column(activity_history::Column::Id)
                        .filter(activity_history::Column::EpisodeId.is_in(c.clone()))
                        .into_tuple()
                        .all(conn)
                        .await?;
                    matched_hids.extend(direct);
                    let via_join: Vec<i64> = activity_history_episodes::Entity::find()
                        .select_only()
                        .column(activity_history_episodes::Column::ActivityHistoryId)
                        .filter(activity_history_episodes::Column::EpisodeId.is_in(c))
                        .into_tuple()
                        .all(conn)
                        .await?;
                    matched_hids.extend(via_join);
                }
                if matched_hids.is_empty() {
                    return Ok(Paginated::new(Vec::new(), norm, 0));
                }
                let mut sorted_hids: Vec<i64> = matched_hids.into_iter().collect();
                sorted_hids.sort_unstable();
                if sorted_hids.len() <= SQL_IN_CHUNK_SIZE {
                    cond = cond.add(activity_history::Column::Id.is_in(sorted_hids));
                } else {
                    // For >500 matching rows, filter in-memory after fetching filtered base cond.
                    let base_rows = activity_history::Entity::find()
                        .filter(cond.clone())
                        .all(conn)
                        .await?;
                    let matched_set: HashSet<i64> = sorted_hids.into_iter().collect();
                    let kept_ids: Vec<i64> = base_rows
                        .into_iter()
                        .map(|r| r.id)
                        .filter(|id| matched_set.contains(id))
                        .collect();
                    if kept_ids.is_empty() {
                        return Ok(Paginated::new(Vec::new(), norm, 0));
                    }
                    // Keep only up to SQL_IN_CHUNK_SIZE if still huge; paginate via subquery-free filter.
                    if kept_ids.len() <= SQL_IN_CHUNK_SIZE {
                        cond = cond.add(activity_history::Column::Id.is_in(kept_ids));
                    } else {
                        let kept_set: HashSet<i64> = kept_ids.into_iter().collect();
                        let order = match filter.sort_direction {
                            SortDirection::Asc => Order::Asc,
                            SortDirection::Desc => Order::Desc,
                        };
                        let mut q_all = activity_history::Entity::find().filter(cond);
                        q_all = match filter.sort_key {
                            ActivityHistorySortKey::Date => {
                                q_all.order_by(activity_history::Column::CreatedAt, order.clone())
                            }
                            ActivityHistorySortKey::SourceTitle => q_all.order_by(
                                Expr::expr(Func::lower(Expr::col(
                                    activity_history::Column::SourceTitle,
                                ))),
                                order.clone(),
                            ),
                            ActivityHistorySortKey::EventType => {
                                q_all.order_by(activity_history::Column::EventType, order.clone())
                            }
                            ActivityHistorySortKey::DownloadId => q_all.order_by(
                                Expr::expr(Func::coalesce([
                                    Expr::col(activity_history::Column::TrackedDownloadId),
                                    Expr::val(0i64),
                                ])),
                                order.clone(),
                            ),
                        };
                        let all_sorted = q_all
                            .order_by(activity_history::Column::Id, order)
                            .all(conn)
                            .await?;
                        let matching: Vec<_> = all_sorted
                            .into_iter()
                            .filter(|r| kept_set.contains(&r.id))
                            .collect();
                        let total = matching.len() as u64;
                        let offset = usize::try_from(norm.offset).unwrap_or(usize::MAX);
                        let page_rows: Vec<_> = matching
                            .into_iter()
                            .skip(offset)
                            .take(norm.page_size as usize)
                            .collect();
                        let mut items: Vec<ActivityHistoryView> =
                            page_rows.into_iter().map(model_to_history_view).collect();
                        let h_ids: Vec<i64> = items.iter().map(|v| v.id.as_i64()).collect();
                        if !h_ids.is_empty() {
                            let mut ep_map = load_activity_history_episodes_map(conn, &h_ids).await?;
                            for view in &mut items {
                                if let Some(eps) = ep_map.remove(&view.id.as_i64())
                                    && !eps.is_empty()
                                {
                                    view.episode_ids = eps;
                                }
                            }
                        }
                        return Ok(Paginated::new(items, norm, total));
                    }
                }
            }
        }

        // Combine event_type and event_types (short-circuiting on explicit empty event_types).
        if filter.event_type.is_none()
            && filter
                .event_types
                .as_ref()
                .is_some_and(Vec::is_empty)
        {
            return Ok(Paginated::new(Vec::new(), norm, 0));
        }
        let mut combined_event_types: Vec<&str> = Vec::new();
        if let Some(et) = filter.event_type {
            combined_event_types.push(et.as_str());
        }
        if let Some(ref ets) = filter.event_types {
            for et in ets {
                let s = et.as_str();
                if !combined_event_types.contains(&s) {
                    combined_event_types.push(s);
                }
            }
        }
        if !combined_event_types.is_empty() {
            cond = cond.add(activity_history::Column::EventType.is_in(combined_event_types));
        }
        if let Some(since) = filter.since {
            cond = cond.add(activity_history::Column::CreatedAt.gte(since.fixed_offset()));
        }
        if let Some(until) = filter.until {
            cond = cond.add(activity_history::Column::CreatedAt.lte(until.fixed_offset()));
        }
        if let Some(download_id) = filter
            .download_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let td_sub = Query::select()
                .column(tracked_downloads::Column::Id)
                .from(tracked_downloads::Entity)
                .and_where(
                    Expr::expr(Func::lower(Expr::col(tracked_downloads::Column::ExternalId)))
                        .eq(Func::lower(Expr::val(download_id))),
                )
                .to_owned();
            let mut dl_cond =
                Condition::any().add(activity_history::Column::TrackedDownloadId.in_subquery(td_sub));
            if let Ok(td_id) = download_id.parse::<i64>()
                && td_id > 0
            {
                dl_cond = dl_cond.add(activity_history::Column::TrackedDownloadId.eq(td_id));
            }
            cond = cond.add(dl_cond);
        }
        if let Some(lib_id) = filter.library_id {
            let mut sub = Query::select();
            sub.column((version_targets::Entity, version_targets::Column::Id))
                .from(version_targets::Entity)
                .and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(lib_id.as_i64()),
                );
            if let Some(ref mts) = filter.media_types
                && !mts.is_empty()
            {
                let mt_strs: Vec<&str> = mts.iter().copied().map(MediaType::as_str).collect();
                sub.join(
                    JoinType::InnerJoin,
                    media_items::Entity,
                    Expr::col((media_items::Entity, media_items::Column::Id))
                        .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
                );
                sub.and_where(
                    Expr::col((media_items::Entity, media_items::Column::MediaType))
                        .is_in(mt_strs),
                );
            }
            cond = cond.add(activity_history::Column::VersionTargetId.in_subquery(sub));
        } else if let Some(ref mts) = filter.media_types
            && !mts.is_empty()
        {
            // Filter via media_item_id when library_id is unset so rows whose version_target_id
            // became NULL (ON DELETE SET NULL) are still returned.
            let mt_strs: Vec<&str> = mts.iter().copied().map(MediaType::as_str).collect();
            let mi_sub = Query::select()
                .column(media_items::Column::Id)
                .from(media_items::Entity)
                .and_where(Expr::col(media_items::Column::MediaType).is_in(mt_strs))
                .to_owned();
            cond = cond.add(activity_history::Column::MediaItemId.in_subquery(mi_sub));
        }

        let total = activity_history::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let order = match filter.sort_direction {
            SortDirection::Asc => Order::Asc,
            SortDirection::Desc => Order::Desc,
        };
        let mut query = activity_history::Entity::find().filter(cond);
        query = match filter.sort_key {
            ActivityHistorySortKey::Date => {
                query.order_by(activity_history::Column::CreatedAt, order.clone())
            }
            ActivityHistorySortKey::SourceTitle => query.order_by(
                Expr::expr(Func::lower(Expr::col(activity_history::Column::SourceTitle))),
                order.clone(),
            ),
            ActivityHistorySortKey::EventType => {
                query.order_by(activity_history::Column::EventType, order.clone())
            }
            ActivityHistorySortKey::DownloadId => query.order_by(
                Expr::expr(Func::coalesce([
                    Expr::col(activity_history::Column::TrackedDownloadId),
                    Expr::val(0i64),
                ])),
                order.clone(),
            ),
        };
        let rows = query
            .order_by(activity_history::Column::Id, order)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let mut items: Vec<ActivityHistoryView> =
            rows.into_iter().map(model_to_history_view).collect();
        let h_ids: Vec<i64> = items.iter().map(|v| v.id.as_i64()).collect();
        if !h_ids.is_empty() {
            let mut ep_map = load_activity_history_episodes_map(conn, &h_ids).await?;
            for view in &mut items {
                if let Some(eps) = ep_map.remove(&view.id.as_i64())
                    && !eps.is_empty()
                {
                    view.episode_ids = eps;
                }
            }
        }
        let mut seen_td_ids = HashSet::new();
        let td_ids: Vec<i64> = items
            .iter()
            .filter_map(|v| v.tracked_download_id.map(|id| id.as_i64()))
            .filter(|&id| seen_td_ids.insert(id))
            .collect();
        if !td_ids.is_empty() {
            let mut ext_by_td: HashMap<i64, String> = HashMap::new();
            for chunk in td_ids.chunks(SQL_IN_CHUNK_SIZE) {
                let pairs: Vec<(i64, Option<String>)> = tracked_downloads::Entity::find()
                    .select_only()
                    .column(tracked_downloads::Column::Id)
                    .column(tracked_downloads::Column::ExternalId)
                    .filter(tracked_downloads::Column::Id.is_in(chunk.iter().copied()))
                    .into_tuple()
                    .all(conn)
                    .await?;
                for (id, ext_opt) in pairs {
                    if let Some(ext) = ext_opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                    {
                        ext_by_td.insert(id, ext);
                    }
                }
            }
            for view in &mut items {
                if let Some(td_id) = view.tracked_download_id.map(|id| id.as_i64())
                    && let Some(ext) = ext_by_td.get(&td_id)
                    && let Some(obj) = view.details.as_object_mut()
                {
                    let has_non_empty = obj
                        .get("external_id")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty());
                    if !has_non_empty {
                        obj.insert("external_id".to_string(), json!(ext));
                    }
                }
            }
        }
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn queue_status(&self) -> Result<QueueStatusView, CoreError> {
        let entries = self.list_queue().await?;
        let mut status = QueueStatusView {
            total_count: entries.len(),
            count: entries.len(),
            ..Default::default()
        };
        for entry in &entries {
            let is_unknown = entry.tracked_download.is_none();
            if is_unknown {
                status.unknown_count += 1;
            }
            let has_error = entry.item.status.eq_ignore_ascii_case("failed")
                || entry.item.status.eq_ignore_ascii_case("error")
                || entry
                    .tracked_download
                    .as_ref()
                    .is_some_and(|t| matches!(t.state, marquee_domain::DownloadState::Failed));
            let has_warning = entry.tracked_download.as_ref().is_some_and(|t| {
                matches!(t.state, marquee_domain::DownloadState::NeedsManualImport)
                    || t.stalled_since.is_some()
                    || t.fatal_tracker_error_since.is_some()
            }) || entry
                .item
                .error_message
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty());
            if has_error {
                status.errors = true;
                if is_unknown {
                    status.unknown_errors = true;
                }
            }
            if has_warning {
                status.warnings = true;
                if is_unknown {
                    status.unknown_warnings = true;
                }
            }
        }
        Ok(status)
    }

    pub async fn mark_tracked_download_failed(
        &self,
        id: TrackedDownloadId,
        blocklist: bool,
    ) -> Result<MarkFailedResult, CoreError> {
        // Pre-peek version_target_id so canonical PG lock order (version_targets SHARE ->
        // tracked_downloads UPDATE) is respected before activity_history FK checks run.
        let peek_target_id: Option<i64> = tracked_downloads::Entity::find_by_id(id.as_i64())
            .select_only()
            .column(tracked_downloads::Column::VersionTargetId)
            .into_tuple::<Option<i64>>()
            .one(self.db.read().conn())
            .await?
            .flatten();

        let now = Utc::now().fixed_offset();
        let res = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    if let Some(vt_id) = peek_target_id {
                        let _ = version_targets::Entity::find_by_id(vt_id)
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?;
                    }
                    let Some(td) = tracked_downloads::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Tracked download {} not found",
                            id.as_i64()
                        )));
                    };

                    let cur_state = td
                        .state
                        .parse::<DownloadState>()
                        .unwrap_or(DownloadState::Failed);
                    match cur_state {
                        DownloadState::Imported
                        | DownloadState::ImportedSeeding
                        | DownloadState::Importing
                        | DownloadState::Relocating
                        | DownloadState::Removed => {
                            return Err(CoreError::Conflict(format!(
                                "Cannot mark download in state '{}' as failed",
                                cur_state.as_str()
                            )));
                        }
                        DownloadState::Submitting
                        | DownloadState::Queued
                        | DownloadState::Downloading
                        | DownloadState::NeedsManualImport
                        | DownloadState::Failed => {}
                    }

                    let was_already_failed = cur_state == DownloadState::Failed;
                    let release_title = td.release_title.clone();
                    let media_item_id = td.media_item_id.map(MediaItemId::new);
                    let version_target_id = td.version_target_id.map(VersionTargetId::new);
                    let client_id = td.client_id;
                    let protocol = td
                        .protocol
                        .parse::<DownloadProtocol>()
                        .unwrap_or(DownloadProtocol::Torrent);
                    let indexer_name = td.indexer_name.clone();
                    let external_id = td.external_id.clone();
                    let download_client_name = if let Some(cid) = td.client_id {
                        download_clients::Entity::find_by_id(cid)
                            .select_only()
                            .column(download_clients::Column::Name)
                            .into_tuple::<String>()
                            .one(tx)
                            .await?
                    } else {
                        None
                    };

                    if !was_already_failed {
                        let mut active: tracked_downloads::ActiveModel = td.into();
                        active.state = Set("failed".to_string());
                        active.status_message = Set(Some("Marked as failed via API".to_string()));
                        active.updated_at = Set(now);
                        active.update(tx).await?;
                    }

                    active_download_claims::Entity::delete_many()
                        .filter(active_download_claims::Column::TrackedDownloadId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;

                    let ep_ids = load_tracked_download_episode_ids_tx(tx, id.as_i64()).await?;
                    let primary_ep_id = ep_ids.first().copied();
                    let blocklist_entry_id = if blocklist {
                        if let Some(existing_id) = find_existing_blocklist_id_tx(
                            tx,
                            media_item_id.map(MediaItemId::as_i64),
                            &release_title,
                            external_id.as_deref(),
                        )
                        .await?
                        {
                            record_blocklist_episodes_tx(tx, existing_id.as_i64(), &ep_ids).await?;
                            Some(existing_id)
                        } else {
                            let inserted = download_blocklist::ActiveModel {
                                media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                                indexer_name: Set(indexer_name.clone()),
                                protocol: Set(protocol.as_str().to_string()),
                                release_title: Set(release_title.clone()),
                                download_id: Set(external_id.clone()),
                                reason: Set("Marked as failed via API".to_string()),
                                created_at: Set(now),
                                ..Default::default()
                            }
                            .insert(tx)
                            .await?;
                            record_blocklist_episodes_tx(tx, inserted.id, &ep_ids).await?;
                            Some(BlocklistId::new(inserted.id))
                        }
                    } else {
                        None
                    };

                    if !was_already_failed {
                        let hist = activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            version_target_id: Set(version_target_id.map(VersionTargetId::as_i64)),
                            episode_id: Set(primary_ep_id),
                            tracked_download_id: Set(Some(id.as_i64())),
                            source_title: Set(release_title.clone()),
                            quality: Set(None),
                            custom_format_score: Set(None),
                            protocol: Set(Some(protocol.as_str().to_string())),
                            indexer_name: Set(indexer_name),
                            download_client_name: Set(download_client_name),
                            details_json: Set(json!({
                                "reason": "Marked as failed via API",
                                "blocklisted": blocklist,
                            })
                            .to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        record_activity_history_episodes_tx(tx, hist.id, &ep_ids).await?;
                    }

                    let ep_domain_ids: Vec<EpisodeId> =
                        ep_ids.iter().copied().map(EpisodeId::new).collect();
                    Ok::<_, CoreError>((
                        MarkFailedResult {
                            blocklisted: blocklist,
                            blocklist_entry_id,
                            version_target_id,
                            media_item_id,
                            release_title,
                            episode_ids: ep_domain_ids,
                            season_number: None,
                            episode_number: None,
                        },
                        client_id,
                        external_id,
                        was_already_failed,
                    ))
                })
            })
            .await?;

        let (mut mark_res, client_id, external_id, was_already_failed) = res;
        if !was_already_failed
            && let (Some(cid), Some(ext)) = (
                client_id,
                external_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty()),
            )
        {
            let read_only_mode = crate::media_fs::load_media_management_config(&self.config_store)
                .await
                .map(|c| c.read_only_mode)
                .unwrap_or(true);
            if let Ok(Some(client_row)) = download_clients::Entity::find_by_id(cid)
                .one(self.db.read().conn())
                .await
            {
                let client_type = client_row
                    .client_type
                    .parse::<marquee_domain::DownloadClientType>()
                    .ok();
                let is_local_fs = client_type.is_some_and(|ct| {
                    marquee_integrations::downloads::client_capabilities(ct).uses_local_filesystem
                });
                let adapter_opt = (!read_only_mode && client_row.remove_failed)
                    .then(|| self.build_client_adapter(&client_row).ok())
                    .flatten();
                let delete_files = if !read_only_mode
                    && client_row.remove_failed
                    && client_row.protocol == "torrent"
                    && !is_local_fs
                {
                    if let Some(ref adapter) = adapter_opt {
                        match tokio::time::timeout(
                            std::time::Duration::from_secs(15),
                            adapter.list_queue(),
                        )
                        .await
                        {
                            Ok(Ok(mut items)) => {
                                let mappings =
                                    self.load_remote_path_rules().await.unwrap_or_default();
                                let cid_str = client_row.id.to_string();
                                for it in &mut items {
                                    super::cdh::apply_mapped_path(
                                        &client_row.base_url,
                                        &cid_str,
                                        it,
                                        &mappings,
                                    );
                                }
                                let live_item = items.iter().find(|i| {
                                    super::cdh::external_ids_match(
                                        client_type,
                                        &i.external_id,
                                        ext,
                                    )
                                });
                                let out_path = live_item
                                    .and_then(|i| {
                                        i.mapped_output_path
                                            .as_deref()
                                            .or(i.remote_output_path.as_deref())
                                    })
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(std::path::Path::new);
                                !self
                                    .client_queue_shares_payload_path(
                                        &client_row,
                                        client_type,
                                        ext,
                                        out_path,
                                        live_item.is_some_and(|i| i.output_path_is_shared_root),
                                        &items,
                                        Some(adapter.as_ref()),
                                        &mappings,
                                    )
                                    .await
                            }
                            Ok(Err(_)) | Err(_) => false,
                        }
                    } else {
                        false
                    }
                } else {
                    true
                };
                self.try_remove_failed_from_client(
                    id.as_i64(),
                    &client_row,
                    ext,
                    ext,
                    delete_files,
                    read_only_mode,
                    adapter_opt.as_deref(),
                )
                .await;
            }
        }
        let (season_number, episode_number) =
            super::cdh::resolve_search_scope_for_episodes(
                self.db.read().conn(),
                &mark_res.episode_ids,
            )
            .await;
        mark_res.season_number = season_number;
        mark_res.episode_number = episode_number;

        self.events.publish(crate::events::DomainEvent::QueueUpdated);
        Ok(mark_res)
    }

    pub async fn mark_history_failed(
        &self,
        history_id: ActivityHistoryId,
    ) -> Result<MarkFailedResult, CoreError> {
        let peek_target_id: Option<i64> = activity_history::Entity::find_by_id(history_id.as_i64())
            .select_only()
            .column(activity_history::Column::VersionTargetId)
            .into_tuple::<Option<i64>>()
            .one(self.db.read().conn())
            .await?
            .flatten();

        let now = Utc::now().fixed_offset();
        enum Outcome {
            Delegated(TrackedDownloadId),
            Done(MarkFailedResult),
        }

        let outcome = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    if let Some(vt_id) = peek_target_id {
                        let _ = version_targets::Entity::find_by_id(vt_id)
                            .lock_shared_pg(tx)
                            .one(tx)
                            .await?;
                    }
                    let Some(row) = activity_history::Entity::find_by_id(history_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "History entry {} not found",
                            history_id.as_i64()
                        )));
                    };
                    if let Some(td_id) = row.tracked_download_id {
                        return Ok::<_, CoreError>(Outcome::Delegated(TrackedDownloadId::new(
                            td_id,
                        )));
                    }

                    match row.event_type.as_str() {
                        "imported" | "upgraded" | "relocated" | "deleted" => {
                            return Err(CoreError::Conflict(format!(
                                "Cannot mark '{}' history entry as failed",
                                row.event_type
                            )));
                        }
                        _ => {}
                    }

                    let protocol = row
                        .protocol
                        .as_deref()
                        .and_then(|s| s.parse::<DownloadProtocol>().ok())
                        .unwrap_or(DownloadProtocol::Torrent);
                    let release_title = row.source_title.clone();
                    let media_item_id = row.media_item_id.map(MediaItemId::new);
                    let version_target_id = row.version_target_id.map(VersionTargetId::new);
                    let indexer_name = row.indexer_name.clone();
                    let raw_ext_id = serde_json::from_str::<serde_json::Value>(&row.details_json)
                        .ok()
                        .and_then(|v| {
                            v.get("external_id")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        });
                    let download_id =
                        crate::acquisition::grab::normalize_external_id(raw_ext_id, protocol);

                    let mut already_failed = matches!(
                        row.event_type.as_str(),
                        "failed" | "import_failed" | "blocklisted"
                    );
                    if !already_failed {
                        let existing_failed_details: Vec<String> = activity_history::Entity::find()
                            .select_only()
                            .column(activity_history::Column::DetailsJson)
                            .filter(
                                activity_history::Column::EventType
                                    .eq(ActivityEventType::Failed.as_str()),
                            )
                            .filter(activity_history::Column::SourceTitle.eq(&release_title))
                            .filter(match version_target_id {
                                Some(tid) => {
                                    activity_history::Column::VersionTargetId.eq(tid.as_i64())
                                }
                                None => activity_history::Column::VersionTargetId.is_null(),
                            })
                            .into_tuple()
                            .all(tx)
                            .await?;
                        already_failed = existing_failed_details.iter().any(|dj| {
                            serde_json::from_str::<serde_json::Value>(dj)
                                .ok()
                                .and_then(|v| v.get("source_history_id").and_then(|x| x.as_i64()))
                                == Some(history_id.as_i64())
                        });
                    }

                    let mut ep_ids = load_activity_history_episode_ids_tx(tx, row.id).await?;
                    if ep_ids.is_empty()
                        && let Some(eid) = row.episode_id
                    {
                        ep_ids.push(eid);
                    }
                    let bl_id = if let Some(existing_id) = find_existing_blocklist_id_tx(
                        tx,
                        media_item_id.map(MediaItemId::as_i64),
                        &release_title,
                        download_id.as_deref(),
                    )
                    .await?
                    {
                        record_blocklist_episodes_tx(tx, existing_id.as_i64(), &ep_ids).await?;
                        existing_id
                    } else {
                        let inserted = download_blocklist::ActiveModel {
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            indexer_name: Set(indexer_name.clone()),
                            protocol: Set(protocol.as_str().to_string()),
                            release_title: Set(release_title.clone()),
                            download_id: Set(download_id.clone()),
                            reason: Set("Marked as failed from history".to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        record_blocklist_episodes_tx(tx, inserted.id, &ep_ids).await?;
                        BlocklistId::new(inserted.id)
                    };

                    if !already_failed {
                        let mut details = json!({
                            "reason": "Marked as failed from history",
                            "source_history_id": history_id.as_i64(),
                        });
                        if let (Some(obj), Some(ext)) = (details.as_object_mut(), &download_id) {
                            obj.insert("external_id".to_string(), json!(ext));
                        }
                        let hist = activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            version_target_id: Set(version_target_id.map(VersionTargetId::as_i64)),
                            episode_id: Set(row.episode_id.or_else(|| ep_ids.first().copied())),
                            tracked_download_id: Set(None),
                            source_title: Set(release_title.clone()),
                            quality: Set(row.quality.clone()),
                            custom_format_score: Set(row.custom_format_score),
                            protocol: Set(Some(protocol.as_str().to_string())),
                            indexer_name: Set(indexer_name),
                            download_client_name: Set(row.download_client_name.clone()),
                            details_json: Set(details.to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        record_activity_history_episodes_tx(tx, hist.id, &ep_ids).await?;
                    }

                    let ep_domain_ids: Vec<EpisodeId> =
                        ep_ids.iter().copied().map(EpisodeId::new).collect();
                    Ok::<_, CoreError>(Outcome::Done(MarkFailedResult {
                        blocklisted: true,
                        blocklist_entry_id: Some(bl_id),
                        version_target_id,
                        media_item_id,
                        release_title,
                        episode_ids: ep_domain_ids,
                        season_number: None,
                        episode_number: None,
                    }))
                })
            })
            .await?;

        match outcome {
            Outcome::Delegated(td_id) => self.mark_tracked_download_failed(td_id, true).await,
            Outcome::Done(mut res) => {
                let (season_number, episode_number) =
                    super::cdh::resolve_search_scope_for_episodes(
                        self.db.read().conn(),
                        &res.episode_ids,
                    )
                    .await;
                res.season_number = season_number;
                res.episode_number = episode_number;
                Ok(res)
            }
        }
    }
}
