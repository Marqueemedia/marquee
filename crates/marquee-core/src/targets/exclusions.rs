//! Import exclusion list CRUD and transactional exclusion recording on media deletion.
//!
//! Owns `TargetService` methods (`list_import_exclusions`, `add_import_exclusion`,
//! `remove_import_exclusion`, `is_excluded`) and `record_import_exclusion_in_tx` over
//! `import_exclusions`. Does *not* own import-list sync scheduling (`import_lists`).
//! Invariants: reads use `ReadDb`; `record_import_exclusion_in_tx` runs inside the caller's
//! `DatabaseTransaction` using dual SQLite/PostgreSQL `ON CONFLICT DO NOTHING`.

use chrono::Utc;
use marquee_domain::{ExternalIdProvider, ImportExclusionId, MediaType};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, QuerySelect, Set,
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
        let conn = self.db.read().conn();
        let norm = page.normalized();
        let total = import_exclusions::Entity::find().count(conn).await?;
        let rows = import_exclusions::Entity::find()
            .order_by_desc(import_exclusions::Column::CreatedAt)
            .order_by_desc(import_exclusions::Column::Id)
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
        if input.tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be positive",
                Some("tmdb_id"),
            ));
        }
        let now = Utc::now().fixed_offset();

        let saved = self
            .db
            .write_tx(|tx| {
                let title = title.clone();
                Box::pin(async move {
                    import_exclusions::ActiveModel {
                        media_type: Set(input.media_type.as_str().to_string()),
                        tmdb_id: Set(input.tmdb_id),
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
        let count = import_exclusions::Entity::find()
            .filter(import_exclusions::Column::MediaType.eq(media_type.as_str()))
            .filter(import_exclusions::Column::TmdbId.eq(tmdb_id))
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
    let provider = ExternalIdProvider::tmdb_for(
        item.media_type.parse::<MediaType>().unwrap_or(MediaType::Series),
    );
    if let Some(ext) = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::MediaItemId.eq(item.id))
        .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
        .one(tx)
        .await?
        && let Ok(tmdb_id) = ext.external_id.trim().parse::<i32>()
        && tmdb_id > 0
    {
        match import_exclusions::Entity::insert(import_exclusions::ActiveModel {
            media_type: Set(item.media_type.clone()),
            tmdb_id: Set(tmdb_id),
            title: Set(item.title.clone()),
            year: Set(item.year),
            created_at: Set(now),
            ..Default::default()
        })
        .on_conflict(
            OnConflict::columns([
                import_exclusions::Column::MediaType,
                import_exclusions::Column::TmdbId,
            ])
            .do_nothing()
            .to_owned(),
        )
        .exec(tx)
        .await
        {
            Ok(_) | Err(sea_orm::DbErr::RecordNotInserted) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

