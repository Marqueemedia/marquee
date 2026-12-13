use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use marquee_db::entities::{media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId};
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Order, Query};
use sea_orm::ConnectionTrait;
use serde_json::{Value, json};

use crate::jobs::{JobContext, JobHandler};

const COLLECTION_DISCOVERY_BATCH_SIZE: usize = 12;
const COLLECTION_DISCOVERY_CONCURRENCY: usize = 6;

/// Scheduled job handler for `metadata_refresh` (refreshes TMDB metadata for indexed items).
pub struct MetadataRefreshJobHandler;

#[async_trait]
impl JobHandler for MetadataRefreshJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Metadata refresh skipped (TMDB API key not configured)",
            })));
        };

        let limit = ctx
            .payload
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 5000);

        let item_ids: Vec<(MediaItemId, String)> = {
            let conn = ctx.runtime.db.read().conn();
            let backend = conn.get_database_backend();

            let mut tmdb_exists = Query::select();
            tmdb_exists
                .expr(Expr::val(1))
                .from(media_external_ids::Entity)
                .and_where(
                    Expr::col((
                        media_external_ids::Entity,
                        media_external_ids::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_external_ids::Entity,
                        media_external_ids::Column::Provider,
                    ))
                    .is_in([
                        ExternalIdProvider::TmdbMovie.as_str(),
                        ExternalIdProvider::TmdbTv.as_str(),
                    ]),
                )
                .and_where(
                    Expr::col((
                        media_external_ids::Entity,
                        media_external_ids::Column::ExternalId,
                    ))
                    .ne(""),
                )
                .and_where(
                    Expr::col((
                        media_external_ids::Entity,
                        media_external_ids::Column::ExternalId,
                    ))
                    .ne("0"),
                );

            // Portable NULLS FIRST ordering on `last_metadata_sync_at` across SQLite + PostgreSQL
            // so never-synced items refresh first and local edits do not delay scheduled syncs.
            let unsynced_first = CaseStatement::new()
                .case(
                    Expr::col((
                        media_items::Entity,
                        media_items::Column::LastMetadataSyncAt,
                    ))
                    .is_null(),
                    0i32,
                )
                .finally(1i32);

            let mut stmt = Query::select();
            stmt.column((media_items::Entity, media_items::Column::Id))
                .column((media_items::Entity, media_items::Column::Title))
                .from(media_items::Entity)
                .and_where(Expr::exists(tmdb_exists))
                .order_by_expr(unsynced_first.into(), Order::Asc)
                .order_by(
                    (media_items::Entity, media_items::Column::LastMetadataSyncAt),
                    Order::Asc,
                )
                .order_by((media_items::Entity, media_items::Column::Id), Order::Asc)
                .limit(limit);

            conn.query_all_raw(backend.build(&stmt))
                .await?
                .into_iter()
                .filter_map(|row| {
                    let id = row.try_get_by_index::<i64>(0).ok()?;
                    let title = row.try_get_by_index::<String>(1).ok()?;
                    Some((MediaItemId::new(id), title))
                })
                .collect()
        };

        if item_ids.is_empty() {
            return Ok(Some(json!({
                "refreshed": 0,
                "message": "No TMDB-matched items to refresh",
            })));
        }

        let total = i32::try_from(item_ids.len()).unwrap_or(i32::MAX);
        let mut refreshed = 0usize;
        let mut failed = 0usize;

        for (idx, (item_id, title)) in item_ids.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Metadata refresh cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(cur, total, Some(format!("Refreshing metadata: {title}")))
                .await;
            match ctx
                .runtime
                .catalog
                .refresh_metadata_with_tmdb_and_quality(
                    item_id,
                    &tmdb,
                    None,
                    Some(&ctx.runtime.quality),
                )
                .await
            {
                Ok(_) => refreshed += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        media_item_id = %item_id,
                        title = %title,
                        error = %err,
                        "metadata refresh failed for item"
                    );
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Metadata refresh finished ({refreshed} refreshed, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(refreshed, failed, "completed scheduled metadata refresh");
        Ok(Some(json!({
            "refreshed": refreshed,
            "failed": failed,
            "message": format!("Refreshed metadata for {refreshed} item(s)"),
        })))
    }
}

/// Scheduled & on-demand job handler for `collection_sync` (discovers collections from
/// TMDB-matched movies and refreshes all TMDB movie collections & parts).
pub struct CollectionSyncJobHandler;

#[async_trait]
impl JobHandler for CollectionSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Collection sync skipped (TMDB API key not configured)",
            })));
        };

        let existing_tmdb_ids: BTreeSet<i32> = ctx
            .runtime
            .catalog
            .list_all_collection_tmdb_ids()
            .await?
            .into_iter()
            .collect();
        let mut tmdb_ids_to_sync = existing_tmdb_ids.clone();

        // Phase 1: Discover collections from existing TMDB-matched movies not yet linked,
        // using bounded concurrency in small batches so cancellation stays responsive.
        let unlinked_movie_tmdb_ids = ctx
            .runtime
            .catalog
            .list_unlinked_movie_tmdb_ids()
            .await?;
        let discover_total = i32::try_from(unlinked_movie_tmdb_ids.len()).unwrap_or(i32::MAX);
        let mut discovered = 0usize;
        let mut checked = 0usize;

        for batch in unlinked_movie_tmdb_ids.chunks(COLLECTION_DISCOVERY_BATCH_SIZE) {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let cur = i32::try_from(checked).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    std::cmp::max(discover_total, 1),
                    Some(format!(
                        "Checking movies for TMDB collections ({checked}/{discover_total})"
                    )),
                )
                .await;

            let sem = tokio::sync::Semaphore::new(COLLECTION_DISCOVERY_CONCURRENCY);
            let results = join_all(batch.iter().copied().map(|movie_tmdb_id| {
                let sem = &sem;
                let tmdb = &tmdb;
                let cancel = &ctx.cancel;
                async move {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    let Ok(_permit) = sem.acquire().await else {
                        return None;
                    };
                    if cancel.is_cancelled() {
                        return None;
                    }
                    match tmdb.movie_details(movie_tmdb_id).await {
                        Ok(details) => details.collection_tmdb_id,
                        Err(err) => {
                            tracing::debug!(
                                movie_tmdb_id,
                                error = %err,
                                "skipping movie during collection discovery"
                            );
                            None
                        }
                    }
                }
            }))
            .await;

            for col_tmdb_id in results.into_iter().flatten() {
                if tmdb_ids_to_sync.insert(col_tmdb_id) && !existing_tmdb_ids.contains(&col_tmdb_id)
                {
                    discovered += 1;
                }
            }
            checked += batch.len();
        }

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Collection sync cancelled");
        }

        if tmdb_ids_to_sync.is_empty() {
            return Ok(Some(json!({
                "discovered": 0,
                "synced": 0,
                "failed": 0,
                "message": "No collections found for your movies",
            })));
        }

        // Phase 2: Sync each discovered & existing collection from TMDB.
        let total = i32::try_from(tmdb_ids_to_sync.len()).unwrap_or(i32::MAX);
        let mut synced = 0usize;
        let mut failed = 0usize;

        for (idx, col_tmdb_id) in tmdb_ids_to_sync.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!(
                        "Syncing collection {}/{total} (TMDB #{col_tmdb_id})",
                        idx + 1
                    )),
                )
                .await;

            match ctx
                .runtime
                .catalog
                .sync_collection_from_tmdb(&tmdb, col_tmdb_id)
                .await
            {
                Ok(_) => synced += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        tmdb_id = col_tmdb_id,
                        error = %err,
                        "failed syncing collection from TMDB"
                    );
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Collection sync finished ({synced} synced, {discovered} newly discovered, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(
            discovered,
            synced,
            failed,
            "completed collection sync"
        );
        Ok(Some(json!({
            "discovered": discovered,
            "synced": synced,
            "failed": failed,
            "message": format!("Synced {synced} collection(s) ({discovered} newly discovered)"),
        })))
    }
}
