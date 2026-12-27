//! Download blocklist, activity history queries, queue status aggregation, and mark-failed mutations.
//!
//! Owns `download_blocklist` CRUD (including bulk/scoped delete & filter), paginated
//! `activity_history` filtering, and failure marking on `AcquisitionService`.
//! Does *not* own live download-client queue removal (`acquisition::cdh::queue`) or release grabbing
//! (`acquisition::grab`).
//! Invariants: read queries use `ReadDb`; case-insensitive download ID matching stays
//! SQLite/PostgreSQL portable; `mark_tracked_download_failed` locks rows and rejects imported rows.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, download_clients, media_items,
    tracked_downloads, version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadProtocol, MediaItemId, MediaType,
    TrackedDownloadId, VersionTargetId,
};
use sea_orm::sea_query::{Expr, ExprTrait, Func, JoinType, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::json;

use crate::error::CoreError;

use super::AcquisitionService;
use super::types::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, BlocklistEntryView,
    BlocklistFilter, MarkFailedResult, QueueStatusView,
};
use super::validation::{
    SQL_IN_CHUNK_SIZE, clean_opt, model_to_blocklist_view, model_to_history_view,
    validate_required_name,
};

fn build_blocklist_condition(filter: &BlocklistFilter) -> Condition {
    let mut cond = Condition::all();
    if let Some(mid) = filter.media_item_id {
        cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid.as_i64()));
    }
    if let Some(ref protos) = filter.protocols
        && !protos.is_empty()
    {
        let strs: Vec<&str> = protos.iter().copied().map(DownloadProtocol::as_str).collect();
        cond = cond.add(download_blocklist::Column::Protocol.is_in(strs));
    }
    if filter.library_id.is_some()
        || filter
            .media_types
            .as_ref()
            .is_some_and(|mts| !mts.is_empty())
    {
        let mut media_sub = Query::select();
        media_sub
            .column((media_items::Entity, media_items::Column::Id))
            .from(media_items::Entity);
        if let Some(lib_id) = filter.library_id {
            media_sub.join(
                JoinType::InnerJoin,
                version_targets::Entity,
                Expr::col((version_targets::Entity, version_targets::Column::MediaItemId))
                    .equals((media_items::Entity, media_items::Column::Id)),
            );
            media_sub.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        if let Some(ref mts) = filter.media_types
            && !mts.is_empty()
        {
            let mt_strs: Vec<&str> = mts.iter().copied().map(MediaType::as_str).collect();
            media_sub.and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).is_in(mt_strs),
            );
        }
        cond = cond.add(download_blocklist::Column::MediaItemId.in_subquery(media_sub));
    }
    cond
}

async fn find_existing_blocklist_id_tx(
    tx: &sea_orm::DatabaseTransaction,
    media_item_id: Option<i64>,
    release_title: &str,
    download_id: Option<&str>,
) -> Result<Option<BlocklistId>, sea_orm::DbErr> {
    let mut cond = Condition::all()
        .add(Expr::expr(Func::lower(Expr::col(download_blocklist::Column::ReleaseTitle))).eq(release_title.trim().to_ascii_lowercase()));
    match media_item_id {
        Some(mid) => cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid)),
        None => cond = cond.add(download_blocklist::Column::MediaItemId.is_null()),
    }
    match download_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(did) => {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(download_blocklist::Column::DownloadId)))
                    .eq(did.to_ascii_lowercase()),
            );
        }
        None => cond = cond.add(download_blocklist::Column::DownloadId.is_null()),
    }
    let found = download_blocklist::Entity::find()
        .select_only()
        .column(download_blocklist::Column::Id)
        .filter(cond)
        .limit(1)
        .into_tuple::<i64>()
        .one(tx)
        .await?;
    Ok(found.map(BlocklistId::new))
}

impl AcquisitionService {
    pub async fn get_blocklist_entry(
        &self,
        id: BlocklistId,
    ) -> Result<Option<BlocklistEntryView>, CoreError> {
        let row = download_blocklist::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?;
        Ok(row.map(model_to_blocklist_view))
    }

    pub async fn get_activity_history_entry(
        &self,
        id: ActivityHistoryId,
    ) -> Result<Option<ActivityHistoryView>, CoreError> {
        let row = activity_history::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?;
        Ok(row.map(model_to_history_view))
    }

    pub async fn list_blocklist(
        &self,
        media_item_id: Option<MediaItemId>,
        page: PageRequest,
    ) -> Result<Paginated<BlocklistEntryView>, CoreError> {
        self.list_blocklist_filtered(
            BlocklistFilter {
                media_item_id,
                ..Default::default()
            },
            page,
        )
        .await
    }

    pub async fn list_blocklist_filtered(
        &self,
        filter: BlocklistFilter,
        page: PageRequest,
    ) -> Result<Paginated<BlocklistEntryView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let cond = build_blocklist_condition(&filter);
        let total = download_blocklist::Entity::find()
            .filter(cond.clone())
            .count(conn)
            .await?;
        let rows = download_blocklist::Entity::find()
            .filter(cond)
            .order_by_desc(download_blocklist::Column::CreatedAt)
            .order_by_desc(download_blocklist::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let items = rows.into_iter().map(model_to_blocklist_view).collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn add_blocklist_entry(
        &self,
        input: AddBlocklistInput,
    ) -> Result<BlocklistEntryView, CoreError> {
        let title = validate_required_name(&input.release_title, 512, "release_title")?;
        let reason = validate_required_name(&input.reason, 512, "reason")?;
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let title = title.clone();
                let reason = reason.clone();
                let indexer_name = clean_opt(input.indexer_name.clone(), 128);
                let download_id = clean_opt(input.download_id.clone(), 255);
                Box::pin(async move {
                    if let Some(media_id) = input.media_item_id
                        && media_items::Entity::find_by_id(media_id.as_i64())
                            .one(tx)
                            .await?
                            .is_none()
                    {
                        return Err(CoreError::NotFound(format!(
                            "Media item {} not found",
                            media_id.as_i64()
                        )));
                    }
                    download_blocklist::ActiveModel {
                        media_item_id: Set(input.media_item_id.map(MediaItemId::as_i64)),
                        indexer_name: Set(indexer_name),
                        protocol: Set(input.protocol.as_str().to_string()),
                        release_title: Set(title),
                        download_id: Set(download_id),
                        reason: Set(reason),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(CoreError::from)
                })
            })
            .await?;

        Ok(model_to_blocklist_view(saved))
    }

    pub async fn delete_blocklist_entry(&self, id: BlocklistId) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = download_blocklist::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Blocklist entry {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    /// Delete multiple blocklist entries atomically in a single chunked write transaction.
    pub async fn delete_blocklist_entries(&self, ids: &[BlocklistId]) -> Result<u64, CoreError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let raw_ids: Vec<i64> = ids.iter().map(|id| id.as_i64()).collect();
        self.db
            .write_tx(|tx| {
                let raw_ids = raw_ids.clone();
                Box::pin(async move {
                    let mut deleted = 0u64;
                    for chunk in raw_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let res = download_blocklist::Entity::delete_many()
                            .filter(download_blocklist::Column::Id.is_in(chunk.iter().copied()))
                            .exec(tx)
                            .await?;
                        deleted = deleted.saturating_add(res.rows_affected);
                    }
                    Ok::<_, CoreError>(deleted)
                })
            })
            .await
    }

    pub async fn clear_blocklist(&self) -> Result<u64, CoreError> {
        self.clear_blocklist_filtered(BlocklistFilter::default())
            .await
    }

    pub async fn clear_blocklist_filtered(&self, filter: BlocklistFilter) -> Result<u64, CoreError> {
        let cond = build_blocklist_condition(&filter);
        self.db
            .write_tx(|tx| {
                let cond = cond.clone();
                Box::pin(async move {
                    let res = download_blocklist::Entity::delete_many()
                        .filter(cond)
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected)
                })
            })
            .await
    }

    pub async fn is_release_blocklisted(
        &self,
        release_title: &str,
        download_id: Option<&str>,
    ) -> Result<bool, CoreError> {
        let title = release_title.trim();
        let did = download_id.map(str::trim).filter(|s| !s.is_empty());
        if title.is_empty() && did.is_none() {
            return Ok(false);
        }
        let mut cond = Condition::any();
        if !title.is_empty() {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(download_blocklist::Column::ReleaseTitle)))
                    .eq(title.to_ascii_lowercase()),
            );
        }
        if let Some(did) = did {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(download_blocklist::Column::DownloadId)))
                    .eq(did.to_ascii_lowercase()),
            );
        }
        let found = download_blocklist::Entity::find()
            .select_only()
            .column(download_blocklist::Column::Id)
            .filter(cond)
            .limit(1)
            .into_tuple::<i64>()
            .one(self.db.read().conn())
            .await?;
        Ok(found.is_some())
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
        if let Some(ep_id) = filter.episode_id {
            cond = cond.add(activity_history::Column::EpisodeId.eq(ep_id.as_i64()));
        }
        if let Some(et) = filter.event_type {
            cond = cond.add(activity_history::Column::EventType.eq(et.as_str()));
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
                        .eq(download_id.to_ascii_lowercase()),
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
        let rows = activity_history::Entity::find()
            .filter(cond)
            .order_by_desc(activity_history::Column::CreatedAt)
            .order_by_desc(activity_history::Column::Id)
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let mut items: Vec<ActivityHistoryView> =
            rows.into_iter().map(model_to_history_view).collect();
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
        let now = Utc::now().fixed_offset();
        let res = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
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

                    if td.state == "imported" {
                        return Err(CoreError::Conflict(
                            "Cannot mark an already imported download as failed".into(),
                        ));
                    }

                    let was_already_failed = td.state == "failed";
                    let release_title = td.release_title.clone();
                    let media_item_id = td.media_item_id.map(MediaItemId::new);
                    let version_target_id = td.version_target_id.map(VersionTargetId::new);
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

                    let blocklist_entry_id = if blocklist {
                        if let Some(existing_id) = find_existing_blocklist_id_tx(
                            tx,
                            media_item_id.map(MediaItemId::as_i64),
                            &release_title,
                            external_id.as_deref(),
                        )
                        .await?
                        {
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
                            Some(BlocklistId::new(inserted.id))
                        }
                    } else {
                        None
                    };

                    if !was_already_failed {
                        activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            version_target_id: Set(version_target_id.map(VersionTargetId::as_i64)),
                            episode_id: Set(None),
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
                    }

                    Ok::<_, CoreError>(MarkFailedResult {
                        blocklisted: blocklist,
                        blocklist_entry_id,
                        version_target_id,
                        media_item_id,
                        release_title,
                    })
                })
            })
            .await?;

        self.events.publish(crate::events::DomainEvent::QueueUpdated);
        Ok(res)
    }

    pub async fn mark_history_failed(
        &self,
        history_id: ActivityHistoryId,
    ) -> Result<MarkFailedResult, CoreError> {
        let now = Utc::now().fixed_offset();
        enum Outcome {
            Delegated(TrackedDownloadId),
            Done(MarkFailedResult),
        }

        let outcome = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(row) = activity_history::Entity::find_by_id(history_id.as_i64())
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

                    let protocol = row
                        .protocol
                        .as_deref()
                        .and_then(|s| s.parse::<DownloadProtocol>().ok())
                        .unwrap_or(DownloadProtocol::Torrent);
                    let release_title = row.source_title.clone();
                    let media_item_id = row.media_item_id.map(MediaItemId::new);
                    let version_target_id = row.version_target_id.map(VersionTargetId::new);
                    let indexer_name = row.indexer_name.clone();

                    let already_failed = matches!(
                        row.event_type.as_str(),
                        "failed" | "deleted" | "download_failed"
                    );

                    let bl_id = if let Some(existing_id) = find_existing_blocklist_id_tx(
                        tx,
                        media_item_id.map(MediaItemId::as_i64),
                        &release_title,
                        None,
                    )
                    .await?
                    {
                        existing_id
                    } else {
                        let inserted = download_blocklist::ActiveModel {
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            indexer_name: Set(indexer_name.clone()),
                            protocol: Set(protocol.as_str().to_string()),
                            release_title: Set(release_title.clone()),
                            download_id: Set(None),
                            reason: Set("Marked as failed from history".to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        BlocklistId::new(inserted.id)
                    };

                    if !already_failed {
                        activity_history::ActiveModel {
                            event_type: Set(ActivityEventType::Failed.as_str().to_string()),
                            media_item_id: Set(media_item_id.map(MediaItemId::as_i64)),
                            version_target_id: Set(version_target_id.map(VersionTargetId::as_i64)),
                            episode_id: Set(row.episode_id),
                            tracked_download_id: Set(None),
                            source_title: Set(release_title.clone()),
                            quality: Set(row.quality.clone()),
                            custom_format_score: Set(row.custom_format_score),
                            protocol: Set(Some(protocol.as_str().to_string())),
                            indexer_name: Set(indexer_name),
                            download_client_name: Set(row.download_client_name.clone()),
                            details_json: Set(json!({
                                "reason": "Marked as failed from history",
                                "source_history_id": history_id.as_i64(),
                            })
                            .to_string()),
                            created_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }

                    Ok::<_, CoreError>(Outcome::Done(MarkFailedResult {
                        blocklisted: true,
                        blocklist_entry_id: Some(bl_id),
                        version_target_id,
                        media_item_id,
                        release_title,
                    }))
                })
            })
            .await?;

        match outcome {
            Outcome::Delegated(td_id) => self.mark_tracked_download_failed(td_id, true).await,
            Outcome::Done(res) => Ok(res),
        }
    }
}
