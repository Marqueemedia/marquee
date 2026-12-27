//! Import exclusion list CRUD and transactional exclusion recording on media deletion.
//!
//! Owns `TargetService` methods (`list_import_exclusions`, `add_import_exclusion`,
//! `remove_import_exclusion`, `is_excluded`, `is_excluded_any`) and `record_import_exclusion_in_tx` over
//! `import_exclusions`. Does *not* own import-list sync scheduling (`import_lists`).
//! Invariants: reads use `ReadDb`; `record_import_exclusion_in_tx` runs inside the caller's
//! `DatabaseTransaction` using dual SQLite/PostgreSQL lookup-before-insert for partial unique indexes.

use chrono::Utc;
use marquee_domain::{ExternalIdProvider, ImportExclusionId, MediaType};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Set,
};

use marquee_db::entities::{import_exclusions, media_external_ids, media_items};
use marquee_db::{PageRequest, Paginated};

use crate::error::{CoreError, is_unique_violation};
use super::TargetService;
use super::types::{AddImportExclusionInput, ImportExclusionView};
use super::validation::model_to_exclusion_view;

impl TargetService {

    pub async fn list_import_exclusions(
        &self,
        page: PageRequest,
    ) -> Result<Paginated<ImportExclusionView>, CoreError> {
        self.list_import_exclusions_scoped(page, None, None, true)
            .await
    }

    pub async fn get_import_exclusion(
        &self,
        id: ImportExclusionId,
    ) -> Result<Option<ImportExclusionView>, CoreError> {
        let row = import_exclusions::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?;
        Ok(row.map(model_to_exclusion_view))
    }

    pub async fn list_import_exclusions_scoped(
        &self,
        page: PageRequest,
        media_types: Option<&[MediaType]>,
        sort_key: Option<&str>,
        sort_desc: bool,
    ) -> Result<Paginated<ImportExclusionView>, CoreError> {
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let mut q = import_exclusions::Entity::find();
        if let Some(mts) = media_types {
            if mts.is_empty() {
                return Ok(Paginated::new(Vec::new(), norm, 0));
            }
            let strs: Vec<&str> = mts.iter().copied().map(MediaType::as_str).collect();
            q = q.filter(import_exclusions::Column::MediaType.is_in(strs));
        }
        let total = q.clone().count(conn).await?;
        let col = match sort_key.map(str::trim).unwrap_or("created_at") {
            "id" => import_exclusions::Column::Id,
            "title" => import_exclusions::Column::Title,
            "year" => import_exclusions::Column::Year,
            "tmdb_id" | "tmdbid" => import_exclusions::Column::TmdbId,
            "tvdb_id" | "tvdbid" => import_exclusions::Column::TvdbId,
            _ => import_exclusions::Column::CreatedAt,
        };
        let ordered = if sort_desc {
            q.order_by_desc(col).order_by_desc(import_exclusions::Column::Id)
        } else {
            q.order_by_asc(col).order_by_asc(import_exclusions::Column::Id)
        };
        let rows = ordered
            .offset(norm.offset)
            .limit(norm.page_size)
            .all(conn)
            .await?;
        let items = rows.into_iter().map(model_to_exclusion_view).collect();
        Ok(Paginated::new(items, norm, total))
    }

    pub async fn add_import_exclusion(
        &self,
        input: AddImportExclusionInput,
    ) -> Result<ImportExclusionView, CoreError> {
        let title = input.title.trim().to_string();
        if title.is_empty() || title.len() > 255 {
            return Err(CoreError::validation(
                "Import exclusion title must be between 1 and 255 characters",
                Some("title"),
            ));
        }
        let tmdb_id = input.tmdb_id.filter(|&id| id > 0);
        let tvdb_id = input.tvdb_id.filter(|&id| id > 0);
        if let Some(raw) = input.tmdb_id
            && raw <= 0
        {
            return Err(CoreError::validation(
                "tmdb_id must be positive",
                Some("tmdb_id"),
            ));
        }
        if let Some(raw) = input.tvdb_id
            && raw <= 0
        {
            return Err(CoreError::validation(
                "tvdb_id must be positive",
                Some("tvdb_id"),
            ));
        }
        if tmdb_id.is_none() && tvdb_id.is_none() {
            return Err(CoreError::validation(
                "At least one of tmdb_id or tvdb_id is required",
                Some("tmdb_id"),
            ));
        }
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let title = title.clone();
                Box::pin(async move {
                    let mut id_cond = Condition::any();
                    if let Some(tid) = tmdb_id {
                        id_cond = id_cond.add(import_exclusions::Column::TmdbId.eq(tid));
                    }
                    if let Some(tvdb) = tvdb_id {
                        id_cond = id_cond.add(import_exclusions::Column::TvdbId.eq(tvdb));
                    }
                    let existing = import_exclusions::Entity::find()
                        .filter(import_exclusions::Column::MediaType.eq(input.media_type.as_str()))
                        .filter(id_cond)
                        .one(tx)
                        .await?;
                    if existing.is_some() {
                        return Err(CoreError::Conflict(
                            "Media item is already import-excluded".to_string(),
                        ));
                    }
                    import_exclusions::ActiveModel {
                        media_type: Set(input.media_type.as_str().to_string()),
                        tmdb_id: Set(tmdb_id),
                        tvdb_id: Set(tvdb_id),
                        title: Set(title),
                        year: Set(input.year),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict("Media item is already import-excluded".to_string())
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;

        Ok(model_to_exclusion_view(saved))
    }

    pub async fn remove_import_exclusion(
        &self,
        id: ImportExclusionId,
    ) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = import_exclusions::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await?;
                    if res.rows_affected == 0 {
                        return Err(CoreError::NotFound(format!(
                            "Import exclusion {} not found",
                            id.as_i64()
                        )));
                    }
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    pub async fn is_excluded(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<bool, CoreError> {
        self.is_excluded_any(media_type, Some(tmdb_id), None).await
    }

    pub async fn is_excluded_any(
        &self,
        media_type: MediaType,
        tmdb_id: Option<i32>,
        tvdb_id: Option<i32>,
    ) -> Result<bool, CoreError> {
        let mut id_cond = Condition::any();
        let mut has_id = false;
        if let Some(tid) = tmdb_id.filter(|&v| v > 0) {
            id_cond = id_cond.add(import_exclusions::Column::TmdbId.eq(tid));
            has_id = true;
        }
        if let Some(tvdb) = tvdb_id.filter(|&v| v > 0) {
            id_cond = id_cond.add(import_exclusions::Column::TvdbId.eq(tvdb));
            has_id = true;
        }
        if !has_id {
            return Ok(false);
        }
        let count = import_exclusions::Entity::find()
            .filter(import_exclusions::Column::MediaType.eq(media_type.as_str()))
            .filter(id_cond)
            .count(self.db.read().conn())
            .await?;
        Ok(count > 0)
    }
}

pub(super) async fn record_import_exclusion_in_tx(
    tx: &DatabaseTransaction,
    item: &media_items::Model,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let media_type = item.media_type.parse::<MediaType>().unwrap_or(MediaType::Series);
    let tmdb_provider = ExternalIdProvider::tmdb_for(media_type);
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(item.id))
        .filter(
            media_external_ids::Column::Provider.is_in([
                tmdb_provider.as_str().to_string(),
                ExternalIdProvider::Tvdb.as_str().to_string(),
            ]),
        )
        .all(tx)
        .await?;

    let mut tmdb_id = None;
    let mut tvdb_id = None;
    for ext in ext_rows {
        if let Ok(parsed) = ext.external_id.trim().parse::<i32>()
            && parsed > 0
        {
            if ext.provider == tmdb_provider.as_str() {
                tmdb_id = Some(parsed);
            } else if ext.provider == ExternalIdProvider::Tvdb.as_str() {
                tvdb_id = Some(parsed);
            }
        }
    }

    if tmdb_id.is_none() && tvdb_id.is_none() {
        return Ok(());
    }

    // Serialize exclusion lookup+insert per external ID on PostgreSQL so a concurrent unique
    // violation never poisons the caller's active transaction (`25P02`).
    let mut lock_keys: Vec<String> = Vec::new();
    if let Some(tid) = tmdb_id {
        lock_keys.push(format!("catalog:exclusion:{}:tmdb:{tid}", item.media_type));
    }
    if let Some(tvdb) = tvdb_id {
        lock_keys.push(format!("catalog:exclusion:{}:tvdb:{tvdb}", item.media_type));
    }
    lock_keys.sort();
    let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
    marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;

    // Dual SQLite/PostgreSQL safe lookup before insert (avoids partial unique index ON CONFLICT pitfalls).
    let mut id_cond = Condition::any();
    if let Some(tid) = tmdb_id {
        id_cond = id_cond.add(import_exclusions::Column::TmdbId.eq(tid));
    }
    if let Some(tvdb) = tvdb_id {
        id_cond = id_cond.add(import_exclusions::Column::TvdbId.eq(tvdb));
    }
    let existing = import_exclusions::Entity::find()
        .filter(import_exclusions::Column::MediaType.eq(&item.media_type))
        .filter(id_cond)
        .one(tx)
        .await?;
    if let Some(ex) = existing {
        // Backfill missing tmdb_id / tvdb_id so future single-ID import-list syncs match it.
        let fill_tmdb = ex.tmdb_id.is_none() && tmdb_id.is_some();
        let fill_tvdb = ex.tvdb_id.is_none() && tvdb_id.is_some();
        if fill_tmdb || fill_tvdb {
            let mut active: import_exclusions::ActiveModel = ex.into();
            if fill_tmdb {
                active.tmdb_id = Set(tmdb_id);
            }
            if fill_tvdb {
                active.tvdb_id = Set(tvdb_id);
            }
            active.update(tx).await?;
        }
        return Ok(());
    }

    import_exclusions::ActiveModel {
        media_type: Set(item.media_type.clone()),
        tmdb_id: Set(tmdb_id),
        tvdb_id: Set(tvdb_id),
        title: Set(item.title.clone()),
        year: Set(item.year),
        created_at: Set(now),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    Ok(())
}

/// Removes any `import_exclusions` rows matching `item`'s media type and TMDB/TVDB IDs inside the
/// caller's write transaction so manual / Arr v3 re-adds transparently unblock future list syncs.
pub(super) async fn clear_import_exclusions_for_item_in_tx(
    tx: &DatabaseTransaction,
    item: &media_items::Model,
) -> Result<u64, CoreError> {
    let media_type = item.media_type.parse::<MediaType>().unwrap_or(MediaType::Series);
    let tmdb_provider = ExternalIdProvider::tmdb_for(media_type);
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(item.id))
        .filter(
            media_external_ids::Column::Provider.is_in([
                tmdb_provider.as_str().to_string(),
                ExternalIdProvider::Tvdb.as_str().to_string(),
            ]),
        )
        .all(tx)
        .await?;

    let mut tmdb_id = None;
    let mut tvdb_id = None;
    for ext in ext_rows {
        if let Ok(parsed) = ext.external_id.trim().parse::<i32>()
            && parsed > 0
        {
            if ext.provider == tmdb_provider.as_str() {
                tmdb_id = Some(parsed);
            } else if ext.provider == ExternalIdProvider::Tvdb.as_str() {
                tvdb_id = Some(parsed);
            }
        }
    }

    if tmdb_id.is_none() && tvdb_id.is_none() {
        return Ok(0);
    }

    // Sonarr v3 stores exclusions under "series" even for anime catalog items, while Marquee
    // deletions of anime targets store "anime"; match both types for non-movie items.
    let scope_types: Vec<&str> = match media_type {
        MediaType::Series | MediaType::Anime => vec!["anime", "series"],
        MediaType::Movie => vec!["movie"],
    };

    let mut lock_keys: Vec<String> = Vec::new();
    for mt in &scope_types {
        if let Some(tid) = tmdb_id {
            lock_keys.push(format!("catalog:exclusion:{mt}:tmdb:{tid}"));
        }
        if let Some(tvdb) = tvdb_id {
            lock_keys.push(format!("catalog:exclusion:{mt}:tvdb:{tvdb}"));
        }
    }
    lock_keys.sort();
    let lock_refs: Vec<&str> = lock_keys.iter().map(String::as_str).collect();
    marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;

    let mut id_cond = Condition::any();
    if let Some(tid) = tmdb_id {
        id_cond = id_cond.add(import_exclusions::Column::TmdbId.eq(tid));
    }
    if let Some(tvdb) = tvdb_id {
        id_cond = id_cond.add(import_exclusions::Column::TvdbId.eq(tvdb));
    }
    let res = import_exclusions::Entity::delete_many()
        .filter(import_exclusions::Column::MediaType.is_in(scope_types))
        .filter(id_cond)
        .exec(tx)
        .await?;
    Ok(res.rows_affected)
}

