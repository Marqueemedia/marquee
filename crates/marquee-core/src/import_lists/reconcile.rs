//! Import list provenance tracking and `sync_level` reconciliation for dropped items.
//!
//! Owns `record_managed_target_provenance` and `reconcile_sync_level` over
//! `import_list_managed_targets` and `import_list_items`. Does *not* own provider fetching (`sync/`).
//! Invariants: fails closed on DB errors (never `.unwrap_or_default()`), chunks `.is_in(...)` at 500,
//! honors `CancellationToken`, and skips targets owned by other enabled global `AddToLibrary` lists.

use std::collections::HashSet;

use chrono::Utc;
use marquee_db::entities::{import_list_items, import_list_managed_targets, import_lists};
use marquee_domain::{ImportListAction, ImportListSyncLevel, VersionTargetId};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio_util::sync::CancellationToken;

use super::ImportListService;
use super::resolve::ResolvedListItem;
use super::types::{ImportListSyncOutcome, ImportListView};
use crate::error::CoreError;

impl ImportListService {
    pub(super) async fn record_managed_target_provenance(
        &self,
        import_list_id: i64,
        version_target_id: i64,
        media_type: String,
        tmdb_id: i32,
    ) {
        let now = Utc::now().fixed_offset();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    import_list_managed_targets::Entity::insert(
                        import_list_managed_targets::ActiveModel {
                            import_list_id: Set(import_list_id),
                            version_target_id: Set(version_target_id),
                            media_type: Set(media_type),
                            tmdb_id: Set(tmdb_id),
                            added_at: Set(now),
                        },
                    )
                    .on_conflict(
                        sea_orm::sea_query::OnConflict::columns([
                            import_list_managed_targets::Column::ImportListId,
                            import_list_managed_targets::Column::VersionTargetId,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .exec_without_returning(tx)
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await;
    }

    pub(super) async fn reconcile_sync_level(
        &self,
        list: &ImportListView,
        resolved: &[ResolvedListItem],
        cancel: &CancellationToken,
        outcome: &mut ImportListSyncOutcome,
    ) -> Result<(), CoreError> {
        const DB_CHUNK_SIZE: usize = 500;

        let active_keys: HashSet<(String, i32)> = resolved
            .iter()
            .map(|item| (item.media_type.as_str().to_string(), item.tmdb_id))
            .collect();

        let (managed, other_managed_target_ids, other_active_keys) = {
            let conn = self.db.read().conn();
            let rows = import_list_managed_targets::Entity::find()
                .filter(import_list_managed_targets::Column::ImportListId.eq(list.id.as_i64()))
                .all(conn)
                .await?;
            let dropped: Vec<import_list_managed_targets::Model> = rows
                .into_iter()
                .filter(|r| !active_keys.contains(&(r.media_type.clone(), r.tmdb_id)))
                .collect();
            if dropped.is_empty() {
                return Ok(());
            }
            let target_ids: Vec<i64> = dropped.iter().map(|r| r.version_target_id).collect();
            let other_list_ids: HashSet<i64> = import_lists::Entity::find()
                .filter(import_lists::Column::Enabled.eq(true))
                .filter(import_lists::Column::Action.eq(ImportListAction::AddToLibrary.as_str()))
                .filter(import_lists::Column::OwnerUserId.is_null())
                .filter(import_lists::Column::Id.ne(list.id.as_i64()))
                .all(conn)
                .await?
                .into_iter()
                .map(|l| l.id)
                .collect();
            let mut shared: HashSet<i64> = HashSet::new();
            let mut other_keys: HashSet<(String, i32)> = HashSet::new();
            if !other_list_ids.is_empty() {
                for chunk in target_ids.chunks(DB_CHUNK_SIZE) {
                    for row in import_list_managed_targets::Entity::find()
                        .filter(
                            import_list_managed_targets::Column::VersionTargetId
                                .is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        if other_list_ids.contains(&row.import_list_id) {
                            shared.insert(row.version_target_id);
                        }
                    }
                }
                let other_ids_vec: Vec<i64> = other_list_ids.iter().copied().collect();
                for chunk in other_ids_vec.chunks(DB_CHUNK_SIZE) {
                    for item_row in import_list_items::Entity::find()
                        .filter(
                            import_list_items::Column::ImportListId.is_in(chunk.iter().copied()),
                        )
                        .all(conn)
                        .await?
                    {
                        other_keys.insert((item_row.media_type, item_row.tmdb_id));
                    }
                }
            }
            (dropped, shared, other_keys)
        };

        for row in managed {
            if cancel.is_cancelled() {
                break;
            }
            if other_managed_target_ids.contains(&row.version_target_id)
                || other_active_keys.contains(&(row.media_type.clone(), row.tmdb_id))
            {
                continue;
            }
            let tid = VersionTargetId::new(row.version_target_id);
            match list.sync_level {
                ImportListSyncLevel::Disabled => {}
                ImportListSyncLevel::LogOnly => {
                    tracing::info!(
                        import_list_id = list.id.as_i64(),
                        list_name = %list.name,
                        version_target_id = row.version_target_id,
                        media_type = %row.media_type,
                        tmdb_id = row.tmdb_id,
                        "Import list sync_level=log_only: item dropped from list"
                    );
                    outcome.sync_level_logged += 1;
                }
                ImportListSyncLevel::Unmonitor => {
                    match self.targets.set_target_monitored(tid, false).await {
                        Ok(()) => {
                            outcome.unmonitored += 1;
                            let lid = list.id.as_i64();
                            let tid_raw = row.version_target_id;
                            let _ = self
                                .db
                                .write_tx(|tx| {
                                    Box::pin(async move {
                                        import_list_managed_targets::Entity::delete_many()
                                            .filter(
                                                import_list_managed_targets::Column::ImportListId
                                                    .eq(lid),
                                            )
                                            .filter(
                                                import_list_managed_targets::Column::VersionTargetId
                                                    .eq(tid_raw),
                                            )
                                            .exec(tx)
                                            .await?;
                                        Ok::<_, CoreError>(())
                                    })
                                })
                                .await;
                        }
                        Err(CoreError::NotFound(_)) => {}
                        Err(err) => {
                            tracing::warn!(
                                import_list_id = list.id.as_i64(),
                                version_target_id = row.version_target_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "Failed unmonitoring dropped import list item"
                            );
                            outcome.errors += 1;
                        }
                    }
                }
                ImportListSyncLevel::RemoveAndKeepFiles => {
                    match self.targets.delete_target(tid, false, false).await {
                        Ok(()) => {
                            outcome.removed += 1;
                        }
                        Err(CoreError::NotFound(_)) => {}
                        Err(err) => {
                            tracing::warn!(
                                import_list_id = list.id.as_i64(),
                                version_target_id = row.version_target_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "Failed removing dropped import list item"
                            );
                            outcome.errors += 1;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// Core-to-Sidecar hook preserving `import_list_managed_targets` provenance when
/// `ReplaceExisting` replaces a sibling version target.
///
/// Registered onto `TargetService` and `ImportService` during `AppRuntime` bootstrap so Core
/// modules never import `import_list_managed_targets` directly.
pub struct ImportListTargetLifecycleHook;

#[async_trait::async_trait]
impl crate::hooks::TargetLifecycleHook for ImportListTargetLifecycleHook {
    async fn on_target_replaced_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        replaced_target_id: VersionTargetId,
        new_target_id: VersionTargetId,
        _new_library_id: marquee_domain::LibraryId,
    ) -> Result<Vec<crate::events::DomainEvent>, CoreError> {
        use marquee_db::PgLockExt;
        use sea_orm::QueryOrder;
        use sea_orm::sea_query::OnConflict;

        let rows = import_list_managed_targets::Entity::find()
            .filter(
                import_list_managed_targets::Column::VersionTargetId
                    .eq(replaced_target_id.as_i64()),
            )
            .order_by_asc(import_list_managed_targets::Column::ImportListId)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let cloned: Vec<import_list_managed_targets::ActiveModel> = rows
            .into_iter()
            .map(|r| import_list_managed_targets::ActiveModel {
                import_list_id: Set(r.import_list_id),
                version_target_id: Set(new_target_id.as_i64()),
                media_type: Set(r.media_type),
                tmdb_id: Set(r.tmdb_id),
                added_at: Set(r.added_at),
            })
            .collect();
        for chunk in cloned.chunks(400) {
            match import_list_managed_targets::Entity::insert_many(chunk.to_vec())
                .on_conflict(
                    OnConflict::columns([
                        import_list_managed_targets::Column::ImportListId,
                        import_list_managed_targets::Column::VersionTargetId,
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
        Ok(Vec::new())
    }

    async fn on_media_merged_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        _from_media_item_id: marquee_domain::MediaItemId,
        to_media_item_id: marquee_domain::MediaItemId,
    ) -> Result<Vec<crate::events::DomainEvent>, CoreError> {
        use marquee_db::PgLockExt;
        use marquee_db::entities::{media_external_ids, media_items, version_targets};
        use sea_orm::sea_query::Expr;
        use sea_orm::{QueryOrder, QuerySelect};

        let Some(dest_item) = media_items::Entity::find_by_id(to_media_item_id.as_i64())
            .one(tx)
            .await?
        else {
            return Ok(Vec::new());
        };
        let tmdb_provider = if dest_item.media_type == "movie" {
            "tmdb_movie"
        } else {
            "tmdb_tv"
        };
        let dest_tmdb_id = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.eq(to_media_item_id.as_i64()))
            .filter(media_external_ids::Column::Provider.eq(tmdb_provider))
            .one(tx)
            .await?
            .and_then(|e| e.external_id.parse::<i32>().ok())
            .filter(|&v| v > 0);
        let target_ids: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::MediaItemId.eq(to_media_item_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .into_tuple::<i64>()
            .all(tx)
            .await?;
        for chunk in target_ids.chunks(400) {
            let locked = import_list_managed_targets::Entity::find()
                .filter(import_list_managed_targets::Column::VersionTargetId.is_in(chunk.to_vec()))
                .order_by_asc(import_list_managed_targets::Column::ImportListId)
                .order_by_asc(import_list_managed_targets::Column::VersionTargetId)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            if locked.is_empty() {
                continue;
            }
            if let Some(new_tmdb) = dest_tmdb_id {
                for row in locked {
                    if row.media_type != dest_item.media_type || row.tmdb_id != new_tmdb {
                        import_list_managed_targets::Entity::update_many()
                            .col_expr(
                                import_list_managed_targets::Column::MediaType,
                                Expr::value(dest_item.media_type.clone()),
                            )
                            .col_expr(
                                import_list_managed_targets::Column::TmdbId,
                                Expr::value(new_tmdb),
                            )
                            .filter(
                                import_list_managed_targets::Column::ImportListId
                                    .eq(row.import_list_id),
                            )
                            .filter(
                                import_list_managed_targets::Column::VersionTargetId
                                    .eq(row.version_target_id),
                            )
                            .exec(tx)
                            .await?;
                    }
                }
            } else {
                import_list_managed_targets::Entity::delete_many()
                    .filter(
                        import_list_managed_targets::Column::VersionTargetId.is_in(chunk.to_vec()),
                    )
                    .exec(tx)
                    .await?;
            }
        }
        Ok(Vec::new())
    }

    async fn on_media_rematched_tx(
        &self,
        tx: &sea_orm::DatabaseTransaction,
        media_item_id: marquee_domain::MediaItemId,
        new_tmdb_id: Option<i32>,
        _new_tvdb_id: Option<i32>,
    ) -> Result<Vec<crate::events::DomainEvent>, CoreError> {
        use marquee_db::PgLockExt;
        use marquee_db::entities::version_targets;
        use sea_orm::{QueryOrder, QuerySelect};

        let target_ids: Vec<i64> = version_targets::Entity::find()
            .select_only()
            .column(version_targets::Column::Id)
            .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
            .order_by_asc(version_targets::Column::Id)
            .into_tuple::<i64>()
            .all(tx)
            .await?;
        for chunk in target_ids.chunks(400) {
            let locked = import_list_managed_targets::Entity::find()
                .filter(import_list_managed_targets::Column::VersionTargetId.is_in(chunk.to_vec()))
                .order_by_asc(import_list_managed_targets::Column::ImportListId)
                .order_by_asc(import_list_managed_targets::Column::VersionTargetId)
                .lock_exclusive_pg(tx)
                .all(tx)
                .await?;
            for row in locked {
                if new_tmdb_id != Some(row.tmdb_id) {
                    import_list_managed_targets::Entity::delete_by_id((
                        row.import_list_id,
                        row.version_target_id,
                    ))
                    .exec(tx)
                    .await?;
                }
            }
        }
        Ok(Vec::new())
    }
}
