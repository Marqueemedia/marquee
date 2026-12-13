use chrono::Utc;
use marquee_db::entities::{activity_history, download_blocklist, media_items, version_targets};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{BlocklistId, MediaItemId, MediaType};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use crate::error::CoreError;

use super::AcquisitionService;
use super::types::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, BlocklistEntryView,
};
use super::validation::{
    clean_opt, model_to_blocklist_view, model_to_history_view, validate_required_name,
};

impl AcquisitionService {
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
        if let Some(et) = filter.event_type {
            cond = cond.add(activity_history::Column::EventType.eq(et.as_str()));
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
}
