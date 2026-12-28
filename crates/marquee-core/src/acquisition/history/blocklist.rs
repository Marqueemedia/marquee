//! Download blocklist CRUD, filtering, bulk deletion, and release lookup on `AcquisitionService`.
//!
//! Owns `download_blocklist` queries/mutations and `find_existing_blocklist_id_tx`.
//! Does *not* own activity history (`history::mod`) or episode join-table primitives
//! (`history::episodes`).
//! Invariants: read queries use `ReadDb`; case-insensitive release/download ID matching stays
//! SQLite/PostgreSQL portable; chunked deletes stay within SQLite's 999 bind parameter cap.

use chrono::Utc;
use marquee_db::entities::{download_blocklist, episodes, media_items, version_targets};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{BlocklistId, DownloadProtocol, EpisodeId, MediaItemId, MediaType};
use sea_orm::sea_query::{Expr, ExprTrait, Func, JoinType, Query};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use super::episodes::{load_blocklist_episodes_map, record_blocklist_episodes_tx};
use crate::acquisition::AcquisitionService;
use crate::acquisition::types::{AddBlocklistInput, BlocklistEntryView, BlocklistFilter};
use crate::acquisition::validation::{
    SQL_IN_CHUNK_SIZE, clean_opt, model_to_blocklist_view, validate_required_name,
};
use crate::error::CoreError;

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

pub(in crate::acquisition) async fn find_existing_blocklist_id_tx(
    tx: &DatabaseTransaction,
    media_item_id: Option<i64>,
    release_title: &str,
    download_id: Option<&str>,
) -> Result<Option<BlocklistId>, sea_orm::DbErr> {
    let mut cond = Condition::all().add(
        Expr::expr(Func::lower(Expr::col(
            download_blocklist::Column::ReleaseTitle,
        )))
        .eq(release_title.trim().to_ascii_lowercase()),
    );
    match media_item_id {
        Some(mid) => cond = cond.add(download_blocklist::Column::MediaItemId.eq(mid)),
        None => cond = cond.add(download_blocklist::Column::MediaItemId.is_null()),
    }
    match download_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(did) => {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::DownloadId,
                )))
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
        let conn = self.db.read().conn();
        let Some(row) = download_blocklist::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
        else {
            return Ok(None);
        };
        let mut view = model_to_blocklist_view(row);
        if let Some(eps) = load_blocklist_episodes_map(conn, &[view.id.as_i64()])
            .await?
            .remove(&view.id.as_i64())
        {
            view.episode_ids = eps;
        }
        Ok(Some(view))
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
        let mut items: Vec<BlocklistEntryView> =
            rows.into_iter().map(model_to_blocklist_view).collect();
        let bl_ids: Vec<i64> = items.iter().map(|i| i.id.as_i64()).collect();
        if !bl_ids.is_empty() {
            let mut eps_map = load_blocklist_episodes_map(conn, &bl_ids).await?;
            for item in &mut items {
                if let Some(eps) = eps_map.remove(&item.id.as_i64()) {
                    item.episode_ids = eps;
                }
            }
        }
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn add_blocklist_entry(
        &self,
        input: AddBlocklistInput,
    ) -> Result<BlocklistEntryView, CoreError> {
        let title = validate_required_name(&input.release_title, 512, "release_title")?;
        let reason = validate_required_name(&input.reason, 512, "reason")?;
        let now = Utc::now().fixed_offset();

        const MAX_BLOCKLIST_EPISODE_IDS: usize = 500;
        if input.episode_ids.iter().any(|e| e.as_i64() <= 0) {
            return Err(CoreError::validation(
                "Episode IDs must be positive integers",
                Some("episode_ids"),
            ));
        }
        let mut ep_ids_raw: Vec<i64> = input.episode_ids.iter().map(|e| e.as_i64()).collect();
        ep_ids_raw.sort_unstable();
        ep_ids_raw.dedup();
        if ep_ids_raw.len() > MAX_BLOCKLIST_EPISODE_IDS {
            return Err(CoreError::validation(
                format!("episode_ids must contain at most {MAX_BLOCKLIST_EPISODE_IDS} entries"),
                Some("episode_ids"),
            ));
        }
        let saved = self
            .db
            .write_tx(|tx| {
                let title = title.clone();
                let reason = reason.clone();
                let indexer_name = clean_opt(input.indexer_name.clone(), 128);
                let download_id = clean_opt(input.download_id.clone(), 255);
                let ep_ids_raw = ep_ids_raw.clone();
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
                    if !ep_ids_raw.is_empty() {
                        let found: std::collections::HashMap<i64, i64> = episodes::Entity::find()
                            .select_only()
                            .column(episodes::Column::Id)
                            .column(episodes::Column::MediaItemId)
                            .filter(episodes::Column::Id.is_in(ep_ids_raw.clone()))
                            .into_tuple::<(i64, i64)>()
                            .all(tx)
                            .await?
                            .into_iter()
                            .collect();
                        for &eid in &ep_ids_raw {
                            let Some(&ep_media_id) = found.get(&eid) else {
                                return Err(CoreError::NotFound(format!("Episode {eid} not found")));
                            };
                            if let Some(media_id) = input.media_item_id
                                && ep_media_id != media_id.as_i64()
                            {
                                return Err(CoreError::validation(
                                    format!(
                                        "Episode {eid} does not belong to media item {}",
                                        media_id.as_i64()
                                    ),
                                    Some("episode_ids"),
                                ));
                            }
                        }
                    }
                    let inserted = download_blocklist::ActiveModel {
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
                    .await?;
                    record_blocklist_episodes_tx(tx, inserted.id, &ep_ids_raw).await?;
                    Ok::<_, CoreError>(inserted)
                })
            })
            .await?;

        let mut view = model_to_blocklist_view(saved);
        view.episode_ids = ep_ids_raw.into_iter().map(EpisodeId::new).collect();
        Ok(view)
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
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::ReleaseTitle,
                )))
                .eq(title.to_ascii_lowercase()),
            );
        }
        if let Some(did) = did {
            cond = cond.add(
                Expr::expr(Func::lower(Expr::col(
                    download_blocklist::Column::DownloadId,
                )))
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
}
