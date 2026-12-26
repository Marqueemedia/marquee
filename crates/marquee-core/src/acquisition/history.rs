//! Download blocklist, activity history queries, queue status aggregation, and mark-failed mutations.
//!
//! Owns `download_blocklist` CRUD, paginated `activity_history` filtering, and failure marking on
//! `AcquisitionService`. Does *not* own live download-client queue removal (`acquisition::cdh::queue`)
//! or release grabbing (`acquisition::grab`).
//! Invariants: read queries use `ReadDb`; case-insensitive download ID matching stays SQLite/PostgreSQL portable.

use chrono::Utc;
use marquee_db::entities::{
    active_download_claims, activity_history, download_blocklist, media_items, tracked_downloads,
    version_targets,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    ActivityEventType, ActivityHistoryId, BlocklistId, DownloadProtocol, MediaItemId, MediaType,
    TrackedDownloadId, VersionTargetId,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use serde_json::json;

use crate::error::CoreError;

use super::AcquisitionService;
use super::types::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, BlocklistEntryView,
    MarkFailedResult, QueueStatusView,
};
use super::validation::{
    clean_opt, model_to_blocklist_view, model_to_history_view, validate_required_name,
};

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
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut cond = Condition::all();
        if let Some(mid) = media_item_id {
            cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid.as_i64()));
        }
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

    pub async fn clear_blocklist(&self) -> Result<u64, CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = download_blocklist::Entity::delete_many().exec(tx).await?;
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
            cond = cond.add(download_blocklist::Column::ReleaseTitle.eq(title));
        }
        if let Some(did) = did {
            cond = cond.add(download_blocklist::Column::DownloadId.eq(did));
        }
        let count = download_blocklist::Entity::find()
            .filter(cond)
            .count(self.db.read().conn())
            .await?;
        Ok(count > 0)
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
            use sea_orm::sea_query::{Expr, ExprTrait, Func, Query};
            let td_sub = Query::select()
                .column(tracked_downloads::Column::Id)
                .from(tracked_downloads::Entity)
                .and_where(
                    Expr::expr(Func::lower(Expr::col(tracked_downloads::Column::ExternalId)))
                        .eq(download_id.to_ascii_lowercase()),
                )
                .to_owned();
            cond = cond.add(activity_history::Column::TrackedDownloadId.in_subquery(td_sub));
        }
        if filter.library_id.is_some()
            || filter
                .media_types
                .as_ref()
                .is_some_and(|mts| !mts.is_empty())
        {
            use sea_orm::sea_query::{Expr, ExprTrait, JoinType, Query};
            let mut sub = Query::select();
            sub.column((version_targets::Entity, version_targets::Column::Id))
                .from(version_targets::Entity);
            if let Some(lib_id) = filter.library_id {
                sub.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(lib_id.as_i64()),
                );
            }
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
        let items = rows.into_iter().map(model_to_history_view).collect();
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
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Tracked download {} not found",
                            id.as_i64()
                        )));
                    };

                    let release_title = td.release_title.clone();
                    let media_item_id = td.media_item_id.map(MediaItemId::new);
                    let version_target_id = td.version_target_id.map(VersionTargetId::new);
                    let protocol = td
                        .protocol
                        .parse::<DownloadProtocol>()
                        .unwrap_or(DownloadProtocol::Torrent);
                    let indexer_name = td.indexer_name.clone();
                    let external_id = td.external_id.clone();

                    let mut active: tracked_downloads::ActiveModel = td.into();
                    active.state = Set("failed".to_string());
                    active.status_message = Set(Some("Marked as failed via API".to_string()));
                    active.updated_at = Set(now);
                    active.update(tx).await?;

                    active_download_claims::Entity::delete_many()
                        .filter(active_download_claims::Column::TrackedDownloadId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;

                    let blocklist_entry_id = if blocklist {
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
                    } else {
                        None
                    };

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
                        download_client_name: Set(None),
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
        let conn = self.db.read().conn();
        let Some(row) = activity_history::Entity::find_by_id(history_id.as_i64())
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound(format!(
                "History entry {} not found",
                history_id.as_i64()
            )));
        };

        if let Some(td_id) = row.tracked_download_id {
            return self
                .mark_tracked_download_failed(TrackedDownloadId::new(td_id), true)
                .await;
        }

        let now = Utc::now().fixed_offset();
        let protocol = row
            .protocol
            .as_deref()
            .and_then(|s| s.parse::<DownloadProtocol>().ok())
            .unwrap_or(DownloadProtocol::Torrent);
        let release_title = row.source_title.clone();
        let media_item_id = row.media_item_id.map(MediaItemId::new);
        let version_target_id = row.version_target_id.map(VersionTargetId::new);
        let indexer_name = row.indexer_name.clone();

        let res = self
            .db
            .write_tx(|tx| {
                let release_title = release_title.clone();
                let indexer_name = indexer_name.clone();
                Box::pin(async move {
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

                    Ok::<_, CoreError>(MarkFailedResult {
                        blocklisted: true,
                        blocklist_entry_id: Some(BlocklistId::new(inserted.id)),
                        version_target_id,
                        media_item_id,
                        release_title,
                    })
                })
            })
            .await?;

        Ok(res)
    }
}
