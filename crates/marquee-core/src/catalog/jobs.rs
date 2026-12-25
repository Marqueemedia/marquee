//! Background job handlers for periodic metadata refresh and monitored collection sync.
//!
//! Owns `MetadataRefreshJobHandler`, `CollectionSyncJobHandler`, and `movie_meets_minimum_availability`.
//! Does *not* own single-item refresh logic (`catalog::refresh`) or dataset syncs (`catalog::sync_jobs`).
//! Invariants: uses portable SQLite/PostgreSQL priority ordering and runs external TMDB calls outside DB write TXs.

use std::collections::{BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use marquee_db::entities::{
    collection_parts, collections, import_exclusions, libraries, media_external_ids, media_items,
    root_folders, version_targets,
};
use marquee_domain::naming::{NamingContext, render_movie_folder};
use marquee_domain::{
    CollectionId, ExternalIdProvider, LibraryId, MediaItemId, MediaType, MinimumAvailability,
    MonitorPreset, QualityProfileId, QueueClass, RootFolderId, RoutingMode, RoutingStage,
    SourceKind,
};
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Order, Query};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
};
use serde_json::{Value, json};

use super::types::{UpsertAliasInput, UpsertMovieInput};
use crate::acquisition::JOB_TARGET_SEARCH;
use crate::http_cache::{load_cached_etag, store_cached_etag};
use crate::jobs::{EnqueueJobRequest, JobContext, JobHandler, target_search_dedup_key};
use crate::media_fs::load_media_management_config;
use crate::routing::EvaluateRoutingInput;
use crate::targets::CreateVersionTargetInput;

const COLLECTION_DISCOVERY_BATCH_SIZE: usize = 12;
const COLLECTION_DISCOVERY_CONCURRENCY: usize = 6;
const CACHE_KEY_TVDB_UPDATES_CURSOR: &str = "tvdb:last_updates_sync_unix";
const TVDB_UPDATES_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
/// Quantize TVDB `/updates?since=...` timestamps to 15-minute UTC boundaries so caching relays
/// can share `/v4/updates` CDN responses across instances without missing any updates.
const TVDB_UPDATES_BUCKET_SECS: i64 = 15 * 60;

/// Evaluate whether a movie satisfies a collection's `MinimumAvailability` threshold.
pub(crate) fn movie_meets_minimum_availability(
    min_avail: MinimumAvailability,
    status: &str,
    in_cinemas_date: Option<&str>,
    digital_release_date: Option<&str>,
    physical_release_date: Option<&str>,
    today: &str,
) -> bool {
    fn clean(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
    let in_cinemas = clean(in_cinemas_date);
    let digital = clean(digital_release_date);
    let physical = clean(physical_release_date);
    let is_released_status = status.trim().eq_ignore_ascii_case("released");

    match min_avail {
        MinimumAvailability::Announced => true,
        MinimumAvailability::InCinemas => {
            in_cinemas.is_some_and(|d| d <= today)
                || digital.is_some_and(|d| d <= today)
                || physical.is_some_and(|d| d <= today)
                || (in_cinemas.is_none()
                    && digital.is_none()
                    && physical.is_none()
                    && is_released_status)
        }
        MinimumAvailability::Released => {
            if digital.is_some_and(|d| d <= today) || physical.is_some_and(|d| d <= today) {
                return true;
            }
            if digital.is_some() || physical.is_some() {
                // Known digital/physical release date is still in the future.
                return false;
            }
            if let Some(cinemas) = in_cinemas {
                return cinemas <= today && is_released_status;
            }
            is_released_status
        }
    }
}

/// Scheduled job handler for `metadata_refresh` (refreshes TMDB/TVDB/TVMaze/AniList metadata for indexed items).
pub struct MetadataRefreshJobHandler;

#[async_trait]
impl JobHandler for MetadataRefreshJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let tmdb_opt = ctx.runtime.settings.tmdb_client().await.ok();
        let tvdb_opt = ctx.runtime.settings.tvdb_client().await.ok();
        if tmdb_opt.is_none() && tvdb_opt.is_none() {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Metadata refresh skipped (neither TVDB nor TMDB is configured)",
            })));
        }

        let limit = ctx
            .payload
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(200)
            .clamp(1, 5000);

        let tvdb_only = tmdb_opt.is_none();

        // Optional incremental TVDB `/updates` priority boost: fetch recently modified TVDB series IDs
        // so shows with newly added episodes refresh first without polling the whole catalog.
        let now_unix = Utc::now().timestamp();
        let mut boosted_tvdb_ids: HashSet<i32> = HashSet::new();
        let mut tvdb_updates_ok = false;
        let mut boosted_truncated = false;
        if let Some(ref tvdb) = tvdb_opt {
            let prev_cursor = load_cached_etag(&ctx.runtime.db, CACHE_KEY_TVDB_UPDATES_CURSOR)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|&ts| ts > 0 && now_unix.saturating_sub(ts) <= TVDB_UPDATES_MAX_AGE_SECS);
            if let Some(since_ts) = prev_cursor {
                let bucketed_since = since_ts - since_ts.rem_euclid(TVDB_UPDATES_BUCKET_SECS);
                match tvdb.series_updates(bucketed_since, 5).await {
                    Ok(records) => {
                        for rec in records {
                            boosted_tvdb_ids.insert(rec.record_id);
                        }
                        tvdb_updates_ok = true;
                    }
                    Err(err) => {
                        tracing::debug!(
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "TVDB /updates (series) check failed during metadata refresh (non-fatal)"
                        );
                    }
                }
                // TVDB `type=series` only reports series-level edits; also poll `type=episodes`
                // so episode-only additions/edits boost their parent `seriesId` (non-fatal).
                match tvdb.episode_updates(bucketed_since, 5).await {
                    Ok(records) => {
                        for rec in records {
                            if let Some(sid) = rec.series_id {
                                boosted_tvdb_ids.insert(sid);
                            }
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "TVDB /updates (episodes) check failed during metadata refresh (non-fatal)"
                        );
                    }
                }
            } else {
                // First run / stale cursor: seed cursor once this job completes cleanly.
                tvdb_updates_ok = true;
            }
        }

        let mut item_ids: Vec<(MediaItemId, String)> = {
            let conn = ctx.runtime.db.read().conn();
            let backend = conn.get_database_backend();

            let mut external_id_exists = Query::select();
            external_id_exists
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
                    .is_in(if tvdb_only {
                        vec![
                            ExternalIdProvider::Tvdb.as_str(),
                            ExternalIdProvider::Imdb.as_str(),
                        ]
                    } else {
                        vec![
                            ExternalIdProvider::TmdbMovie.as_str(),
                            ExternalIdProvider::TmdbTv.as_str(),
                            ExternalIdProvider::Tvdb.as_str(),
                            ExternalIdProvider::Imdb.as_str(),
                        ]
                    }),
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

            // Portable priority ordering across SQLite + PostgreSQL:
            // 0 = never synced & healthy, 1 = previously synced & healthy,
            // 2 = recently failed (rotated to the back ordered by oldest failure first).
            let refresh_priority = CaseStatement::new()
                .case(
                    Expr::col((
                        media_items::Entity,
                        media_items::Column::MetadataRefreshFailedAt,
                    ))
                    .is_not_null(),
                    2i32,
                )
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
                .and_where(Expr::exists(external_id_exists))
                .order_by_expr(refresh_priority.into(), Order::Asc)
                .order_by(
                    (media_items::Entity, media_items::Column::LastMetadataSyncAt),
                    Order::Asc,
                )
                .order_by(
                    (
                        media_items::Entity,
                        media_items::Column::MetadataRefreshFailedAt,
                    ),
                    Order::Asc,
                )
                .order_by((media_items::Entity, media_items::Column::Id), Order::Asc)
                .limit(limit);
            if tvdb_only {
                stmt.and_where(
                    Expr::col((media_items::Entity, media_items::Column::MediaType))
                        .ne(MediaType::Movie.as_str()),
                );
            }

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

        if !boosted_tvdb_ids.is_empty() {
            let conn = ctx.runtime.db.read().conn();
            let tvdb_strs: Vec<String> = boosted_tvdb_ids.iter().map(ToString::to_string).collect();
            let mut boosted_media_ids: Vec<i64> = Vec::new();
            for chunk in tvdb_strs.chunks(500) {
                let rows = media_external_ids::Entity::find()
                    .filter(
                        media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()),
                    )
                    .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
                    .all(conn)
                    .await
                    .unwrap_or_default();
                boosted_media_ids.extend(rows.into_iter().map(|r| r.media_item_id));
            }
            if !boosted_media_ids.is_empty() {
                let boosted_set: HashSet<i64> = boosted_media_ids.iter().copied().collect();
                let dedup_ids: Vec<i64> = boosted_set.iter().copied().collect();
                let mut boosted_models = Vec::new();
                for chunk in dedup_ids.chunks(500) {
                    let rows = media_items::Entity::find()
                        .filter(media_items::Column::Id.is_in(chunk.iter().copied()))
                        .all(conn)
                        .await
                        .unwrap_or_default();
                    boosted_models.extend(rows);
                }
                // Deterministic priority: healthy items before recently failed items, then by Id.
                boosted_models.sort_by_key(|m| (m.metadata_refresh_failed_at.is_some(), m.id));
                let mut boosted_items: Vec<(MediaItemId, String)> = boosted_models
                    .into_iter()
                    .map(|m| (MediaItemId::new(m.id), m.title))
                    .collect();
                if boosted_items.len() > limit as usize {
                    boosted_truncated = true;
                }
                item_ids.retain(|(id, _)| !boosted_set.contains(&id.as_i64()));
                boosted_items.extend(item_ids);
                boosted_items.truncate(limit as usize);
                item_ids = boosted_items;
            }
        }

        if item_ids.is_empty() {
            if tvdb_updates_ok {
                let _ = store_cached_etag(
                    &ctx.runtime.db,
                    CACHE_KEY_TVDB_UPDATES_CURSOR,
                    &now_unix.to_string(),
                    chrono::Duration::days(15),
                )
                .await;
            }
            return Ok(Some(json!({
                "refreshed": 0,
                "message": "No matched items to refresh",
            })));
        }

        let total = i32::try_from(item_ids.len()).unwrap_or(i32::MAX);
        let mut refreshed = 0usize;
        let mut not_modified = 0usize;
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
                .refresh_media_metadata_if_modified(
                    item_id,
                    Some(&ctx.runtime.quality),
                    &ctx.runtime.settings,
                )
                .await
            {
                Ok(true) => refreshed += 1,
                Ok(false) => not_modified += 1,
                Err(err) => {
                    failed += 1;
                    tracing::warn!(
                        media_item_id = %item_id,
                        title = %title,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "metadata refresh failed for item"
                    );
                    let failed_at = Utc::now().fixed_offset();
                    let mid = item_id.as_i64();
                    let _ = ctx
                        .runtime
                        .db
                        .write_tx(|tx| {
                            Box::pin(async move {
                                media_items::Entity::update_many()
                                    .col_expr(
                                        media_items::Column::MetadataRefreshFailedAt,
                                        Expr::value(Some(failed_at)),
                                    )
                                    .filter(media_items::Column::Id.eq(mid))
                                    .exec(tx)
                                    .await?;
                                Ok::<(), sea_orm::DbErr>(())
                            })
                        })
                        .await;
                }
            }
        }

        // Only advance the TVDB `/updates` cursor after the loop completes without cancellation
        // or boosted-item truncation so missed updates are never silently dropped.
        if tvdb_updates_ok && !boosted_truncated {
            let _ = store_cached_etag(
                &ctx.runtime.db,
                CACHE_KEY_TVDB_UPDATES_CURSOR,
                &now_unix.to_string(),
                chrono::Duration::days(15),
            )
            .await;
        }

        let summary_msg = if not_modified > 0 {
            format!(
                "Metadata refresh finished ({refreshed} refreshed, {not_modified} unchanged, {failed} failed)"
            )
        } else {
            format!("Metadata refresh finished ({refreshed} refreshed, {failed} failed)")
        };
        let _ = ctx
            .report_progress(total, total, Some(summary_msg))
            .await;

        tracing::info!(
            refreshed,
            not_modified,
            failed,
            "completed scheduled metadata refresh"
        );
        let result_msg = if not_modified > 0 {
            format!("Refreshed metadata for {refreshed} item(s) ({not_modified} unchanged)")
        } else {
            format!("Refreshed metadata for {refreshed} item(s)")
        };
        Ok(Some(json!({
            "refreshed": refreshed,
            "not_modified": not_modified,
            "failed": failed,
            "message": result_msg,
        })))
    }
}

/// Scheduled & on-demand job handler for `collection_sync` (discovers collections from
/// unchecked TMDB-matched movies, refreshes all TMDB movie collections & parts, and
/// runs monitored collection automation).
pub struct CollectionSyncJobHandler;

#[async_trait]
impl JobHandler for CollectionSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await else {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Collection sync skipped (TMDB metadata is disabled or not configured)",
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

        // Phase 1: Discover collections ONLY from unchecked unlinked movies
        // (`collection_id IS NULL AND collection_checked_at IS NULL`), stamping
        // `collection_checked_at` after each successful probe so standalone movies are never
        // re-polled in subsequent runs.
        let unlinked_movies = ctx
            .runtime
            .catalog
            .list_unlinked_unchecked_movies()
            .await?;
        let discover_total = i32::try_from(unlinked_movies.len()).unwrap_or(i32::MAX);
        let mut discovered = 0usize;
        let mut checked = 0usize;

        for batch in unlinked_movies.chunks(COLLECTION_DISCOVERY_BATCH_SIZE) {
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
            let results = join_all(batch.iter().copied().map(|(media_item_id, movie_tmdb_id)| {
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
                        Ok(details) => Some((media_item_id, details.collection_tmdb_id)),
                        Err(err) => {
                            tracing::debug!(
                                media_item_id = %media_item_id,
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

            let mut checked_item_ids = Vec::with_capacity(batch.len());
            for (media_item_id, col_opt) in results.into_iter().flatten() {
                checked_item_ids.push(media_item_id);
                if let Some(col_tmdb_id) = col_opt
                    && tmdb_ids_to_sync.insert(col_tmdb_id)
                    && !existing_tmdb_ids.contains(&col_tmdb_id)
                {
                    discovered += 1;
                }
            }
            if !checked_item_ids.is_empty()
                && let Err(err) = ctx
                    .runtime
                    .catalog
                    .mark_movies_collection_checked(&checked_item_ids)
                    .await
            {
                tracing::warn!(
                    error = %err,
                    "failed stamping collection_checked_at after collection discovery batch"
                );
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
                "added_movies": 0,
                "searches_enqueued": 0,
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

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Collection sync cancelled");
        }

        // Phase 3: Monitored Collection Automation — add qualifying missing parts, create
        // version targets with SourceKind::Collection, and optionally enqueue target_search.
        let media_cfg = load_media_management_config(&ctx.runtime.config_store).await?;
        let (monitored_cols, excluded_tmdb_ids, movie_libs, root_folders_by_lib) = {
            let conn = ctx.runtime.db.read().conn();
            let cols = collections::Entity::find()
                .filter(collections::Column::Monitored.eq(true))
                .order_by_asc(collections::Column::Id)
                .all(conn)
                .await?;
            if cols.is_empty() {
                (cols, HashSet::new(), Vec::new(), HashMap::new())
            } else {
                let excluded: HashSet<i32> = import_exclusions::Entity::find()
                    .filter(import_exclusions::Column::MediaType.eq(MediaType::Movie.as_str()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .filter_map(|e| e.tmdb_id)
                    .collect();
                let libs = libraries::Entity::find()
                    .filter(libraries::Column::MediaType.eq(MediaType::Movie.as_str()))
                    .order_by_desc(libraries::Column::IsDefault)
                    .order_by_asc(libraries::Column::Id)
                    .all(conn)
                    .await?;
                let rfs = root_folders::Entity::find()
                    .order_by_asc(root_folders::Column::Id)
                    .all(conn)
                    .await?;
                let mut rfs_by_lib: HashMap<i64, Vec<root_folders::Model>> = HashMap::new();
                for rf in rfs {
                    rfs_by_lib.entry(rf.library_id).or_default().push(rf);
                }
                (cols, excluded, libs, rfs_by_lib)
            }
        };

        let libs_by_id: HashMap<i64, &libraries::Model> =
            movie_libs.iter().map(|l| (l.id, l)).collect();
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let mut added_movies = 0usize;
        let mut searches_enqueued = 0usize;

        for col in monitored_cols {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Collection sync cancelled");
            }
            let missing_parts = {
                let conn = ctx.runtime.db.read().conn();
                collection_parts::Entity::find()
                    .filter(collection_parts::Column::CollectionId.eq(col.id))
                    .filter(collection_parts::Column::MediaItemId.is_null())
                    .order_by_asc(collection_parts::Column::ReleaseDate)
                    .order_by_asc(collection_parts::Column::TmdbMovieId)
                    .all(conn)
                    .await?
            };
            if missing_parts.is_empty() {
                continue;
            }
            let min_avail = col
                .minimum_availability
                .parse::<MinimumAvailability>()
                .unwrap_or(MinimumAvailability::Released);

            for part in missing_parts {
                if ctx.cancel.is_cancelled() {
                    anyhow::bail!("Collection sync cancelled");
                }
                if part.tmdb_movie_id <= 0 || excluded_tmdb_ids.contains(&part.tmdb_movie_id) {
                    continue;
                }

                let details = match tmdb.movie_details(part.tmdb_movie_id).await {
                    Ok(d) => d,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            tmdb_movie_id = part.tmdb_movie_id,
                            error = %err,
                            "failed fetching TMDB movie details for monitored collection part"
                        );
                        continue;
                    }
                };

                if !movie_meets_minimum_availability(
                    min_avail,
                    &details.status,
                    details.in_cinemas_date.as_deref(),
                    details.digital_release_date.as_deref(),
                    details.physical_release_date.as_deref(),
                    &today,
                ) {
                    continue;
                }

                let mut ext_ids = vec![(
                    ExternalIdProvider::TmdbMovie,
                    details.tmdb_id.to_string(),
                )];
                if let Some(ref imdb) = details.imdb_id {
                    ext_ids.push((ExternalIdProvider::Imdb, imdb.clone()));
                }
                let mut aliases = Vec::new();
                if let Some(orig) = details
                    .original_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&details.title))
                {
                    aliases.push(UpsertAliasInput {
                        alias: orig.to_string(),
                        language: details.original_language.clone(),
                        source: "tmdb".to_string(),
                    });
                }

                let item = match ctx
                    .runtime
                    .catalog
                    .upsert_movie(UpsertMovieInput {
                        title: details.title.clone(),
                        year: details.year,
                        overview: details.overview.clone(),
                        status: Some(details.status.clone()),
                        poster_url: details.poster_url.clone(),
                        backdrop_url: details.backdrop_url.clone(),
                        runtime_mins: details.runtime_mins,
                        content_rating: details.content_rating.clone(),
                        original_language: details.original_language.clone(),
                        collection_id: Some(CollectionId::new(col.id)),
                        in_cinemas_date: details.in_cinemas_date.clone(),
                        digital_release_date: details.digital_release_date.clone(),
                        physical_release_date: details.physical_release_date.clone(),
                        external_ids: ext_ids,
                        aliases,
                        genres: details.genres.clone(),
                        synced_now: true,
                    })
                    .await
                {
                    Ok(item) => item,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            tmdb_movie_id = part.tmdb_movie_id,
                            error = %err,
                            "failed upserting movie from monitored collection"
                        );
                        continue;
                    }
                };

                let _ = ctx
                    .runtime
                    .catalog
                    .mark_movies_collection_checked(&[item.id])
                    .await;

                // Skip target creation if a version target already exists for this media item.
                let existing_targets = {
                    let conn = ctx.runtime.db.read().conn();
                    version_targets::Entity::find()
                        .filter(version_targets::Column::MediaItemId.eq(item.id.as_i64()))
                        .count(conn)
                        .await?
                };
                if existing_targets > 0 {
                    continue;
                }

                let routing_eval = if col.library_id.is_none() || col.root_folder_id.is_none() {
                    ctx.runtime
                        .routing
                        .evaluate_for_context(EvaluateRoutingInput {
                            stage: RoutingStage::Add,
                            media_type: MediaType::Movie,
                            media_item_id: Some(item.id),
                            tag_ids: Vec::new(),
                            genre_ids: item.genres.iter().map(|g| g.id).collect(),
                            quality_profile_id: col
                                .quality_profile_id
                                .map(QualityProfileId::new),
                            has_file: false,
                            file_resolution: None,
                            file_hdr_format: None,
                            content_rating: item.content_rating.clone(),
                            original_language: item.original_language.clone(),
                            edition: None,
                            proposed_folder_path: None,
                            proposed_label: None,
                            moving_target_id: None,
                        })
                        .await
                        .ok()
                } else {
                    None
                };

                let resolved_lib_id = col
                    .library_id
                    .map(LibraryId::new)
                    .or_else(|| {
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.target_library_id)
                    })
                    .or_else(|| movie_libs.first().map(|l| LibraryId::new(l.id)));

                let Some(lib_id) = resolved_lib_id else {
                    tracing::warn!(
                        collection_id = col.id,
                        "skipping monitored collection automation: no movie library available"
                    );
                    break;
                };

                let lib_rfs = root_folders_by_lib.get(&lib_id.as_i64());
                let rf_belongs = |rf_id: i64| {
                    lib_rfs.is_some_and(|list| list.iter().any(|rf| rf.id == rf_id))
                };
                let resolved_rf_id = col
                    .root_folder_id
                    .filter(|&rf_id| rf_belongs(rf_id))
                    .map(RootFolderId::new)
                    .or_else(|| {
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.target_root_folder_id)
                            .filter(|rf_id| rf_belongs(rf_id.as_i64()))
                    })
                    .or_else(|| {
                        lib_rfs
                            .and_then(|list| list.first())
                            .map(|rf| RootFolderId::new(rf.id))
                    });

                let Some(rf_id) = resolved_rf_id else {
                    tracing::warn!(
                        collection_id = col.id,
                        library_id = %lib_id,
                        "skipping monitored collection automation: no root folder for movie library"
                    );
                    break;
                };

                let resolved_profile_id = col
                    .quality_profile_id
                    .map(QualityProfileId::new)
                    .or_else(|| {
                        libs_by_id
                            .get(&lib_id.as_i64())
                            .and_then(|l| l.default_quality_profile_id)
                            .map(QualityProfileId::new)
                    });

                let rendered_folder = render_movie_folder(
                    &media_cfg,
                    &NamingContext {
                        title: item.title.clone(),
                        year: item.year,
                        tmdb_id: Some(details.tmdb_id),
                        imdb_id: details.imdb_id.clone(),
                        ..Default::default()
                    },
                );
                let folder_path = if rendered_folder.trim().is_empty() {
                    match item.year {
                        Some(y) => format!("{} ({y})", item.title),
                        None => item.title.clone(),
                    }
                } else {
                    rendered_folder
                };

                let label = routing_eval
                    .as_ref()
                    .and_then(|r| r.resolved_label.clone())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Default".to_string());
                let (routing_mode, routed_by_rule_id) = if col.library_id.is_some() {
                    (RoutingMode::Pinned, None)
                } else {
                    (
                        RoutingMode::Auto,
                        routing_eval
                            .as_ref()
                            .and_then(|r| r.evaluation.matched_rule_id),
                    )
                };

                let created = match ctx
                    .runtime
                    .targets
                    .create_target_with_routing(
                        CreateVersionTargetInput {
                            media_item_id: item.id,
                            library_id: lib_id,
                            root_folder_id: rf_id,
                            label,
                            folder_path,
                            quality_profile_id: resolved_profile_id,
                            monitored: true,
                            monitor_preset: MonitorPreset::All,
                            monitor_new_items: marquee_domain::MonitorNewItems::All,
                            edition: None,
                            preferred_language: None,
                            minimum_availability: min_avail,
                            use_season_folders: false,
                            source_kind: SourceKind::Collection,
                            tag_ids: Vec::new(),
                            inherit_library_defaults: true,
                        },
                        routing_mode,
                        routed_by_rule_id,
                    )
                    .await
                {
                    Ok(t) => t,
                    Err(err) => {
                        failed += 1;
                        tracing::warn!(
                            collection_id = col.id,
                            media_item_id = %item.id,
                            error = %err,
                            "failed creating version target for monitored collection movie"
                        );
                        continue;
                    }
                };
                added_movies += 1;

                if col.search_on_add && !media_cfg.read_only_mode {
                    let target_id = created.summary.id;
                    if let Err(err) = ctx
                        .runtime
                        .jobs
                        .enqueue(EnqueueJobRequest {
                            kind: JOB_TARGET_SEARCH.to_string(),
                            queue_class: QueueClass::ExternalApi,
                            dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                            priority: 10,
                            payload: json!({ "version_target_id": target_id.as_i64() }),
                            max_attempts: 1,
                            created_by_user_id: None,
                        })
                        .await
                    {
                        tracing::warn!(
                            collection_id = col.id,
                            version_target_id = %target_id,
                            error = %err,
                            "failed enqueuing target_search for monitored collection movie"
                        );
                    } else {
                        searches_enqueued += 1;
                    }
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Collection sync finished ({synced} synced, {discovered} newly discovered, {added_movies} added, {failed} failed)"
                )),
            )
            .await;

        tracing::info!(
            discovered,
            synced,
            added_movies,
            searches_enqueued,
            failed,
            "completed collection sync"
        );
        Ok(Some(json!({
            "discovered": discovered,
            "synced": synced,
            "added_movies": added_movies,
            "searches_enqueued": searches_enqueued,
            "failed": failed,
            "message": format!("Synced {synced} collection(s) ({discovered} newly discovered, {added_movies} added)"),
        })))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_db::entities::{import_exclusions, jobs as jobs_entity};
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{MinimumAvailability, SourceKind};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::catalog::{
        JOB_COLLECTION_SYNC, JOB_METADATA_REFRESH, UpdateCollectionInput, UpsertCollectionInput,
        UpsertCollectionPartInput,
    };
    use crate::crypto::SecretKey;
    use crate::libraries::CreateLibraryInput;
    use crate::media_fs::save_media_management_config;
    use crate::runtime::AppRuntime;
    use crate::settings::{MetadataSettings, UpdateMetadataSettingsInput};

    async fn run_job_sync(rt: &Arc<AppRuntime>, kind: &str, payload: Value) -> Value {
        let enq = rt
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: kind.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: None,
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        let dispatched = rt.jobs.dispatch_due_once(rt).await.unwrap();
        assert!(dispatched >= 1);
        for _ in 0..250 {
            let view = rt.jobs.get(enq.job_id).await.unwrap();
            if view.state == marquee_domain::JobState::Succeeded {
                return view.result.unwrap_or(Value::Null);
            }
            if view.state == marquee_domain::JobState::Failed {
                panic!("job failed: {:?}", view.error_message);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("job did not finish in time");
    }

    #[test]
    fn movie_meets_minimum_availability_checks_all_modes() {
        let today = "2025-06-15";
        // Announced accepts everything
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::Announced,
            "announced",
            Some("2026-01-01"),
            None,
            None,
            today
        ));
        // InCinemas accepts in-cinemas past date, rejects future-only
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::InCinemas,
            "released",
            Some("2025-06-01"),
            Some("2025-09-01"),
            None,
            today
        ));
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::InCinemas,
            "announced",
            Some("2025-07-01"),
            None,
            None,
            today
        ));
        // Released rejects future digital/physical even if in_cinemas is past
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "released",
            Some("2025-06-01"),
            Some("2025-09-01"),
            None,
            today
        ));
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "released",
            Some("2025-04-01"),
            Some("2025-06-10"),
            None,
            today
        ));
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "unknown",
            None,
            None,
            None,
            today
        ));
    }

    #[tokio::test]
    async fn collection_sync_stops_n_plus_1_storm_and_automates_monitored_collections() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let movies_dir = tmp.path().join("movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        // Standalone movie (tmdb 100): must be queried AT MOST ONCE across 2 sync runs!
        Mock::given(method("GET"))
            .and(path("/movie/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 100,
                "title": "Standalone",
                "release_date": "2020-01-01",
                "status": "Released",
                "belongs_to_collection": null
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Monitored collection 900 with 3 missing parts:
        // - 201: released, allowed -> added + target created (SourceKind::Collection)
        // - 202: in import_exclusions -> skipped
        // - 203: unreleased (digital 2099-01-01) -> skipped under Released
        Mock::given(method("GET"))
            .and(path("/collection/900"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 900,
                "name": "Test Trilogy",
                "parts": [
                    { "id": 201, "title": "Part One", "release_date": "2020-01-01" },
                    { "id": 202, "title": "Part Two Excluded", "release_date": "2021-01-01" },
                    { "id": 203, "title": "Part Three Future", "release_date": "2099-01-01" }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/201"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 201,
                "title": "Part One",
                "release_date": "2020-01-01",
                "status": "Released",
                "runtime": 120,
                "original_language": "en"
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/203"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 203,
                "title": "Part Three Future",
                "release_date": "2099-01-01",
                "status": "Planned"
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let rt = Arc::new(AppRuntime::new(
            db.clone(),
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: server.uri(),
                    ..Default::default()
                },
                tmdb_api_key: Some("test-key".to_string()),
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
            })
            .await
            .unwrap();

        let lib = rt
            .libraries
            .create(CreateLibraryInput {
                name: "Movies".to_string(),
                media_type: MediaType::Movie,
                root_folders: vec![movies_dir.to_string_lossy().to_string()],
                default_quality_profile_id: None,
                default_monitor_preset: MonitorPreset::All,
                default_minimum_availability: MinimumAvailability::Released,
                default_use_season_folders: false,
                monitor_on_scan: true,
                scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                enabled: true,
                is_default: false,
                default_tag_ids: Vec::new(),
            })
            .await
            .unwrap();

        // Seed standalone movie 100
        rt.catalog
            .upsert_movie(UpsertMovieInput {
                title: "Standalone".to_string(),
                year: Some(2020),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "100".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        // Seed exclusion for movie 202
        let now = Utc::now().fixed_offset();
        db.write_tx(|tx| {
            Box::pin(async move {
                import_exclusions::ActiveModel {
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(Some(202)),
                    tvdb_id: Set(None),
                    title: Set("Part Two Excluded".to_string()),
                    year: Set(Some(2021)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

        // Seed monitored collection 900 with search_on_add = true
        let col = rt
            .catalog
            .upsert_collection(UpsertCollectionInput {
                tmdb_id: 900,
                title: "Test Trilogy".to_string(),
                overview: None,
                poster_url: None,
                backdrop_url: None,
                parts: vec![UpsertCollectionPartInput {
                    tmdb_movie_id: 201,
                    title: "Part One".to_string(),
                    year: Some(2020),
                    poster_url: None,
                    release_date: Some("2020-01-01".to_string()),
                }],
            })
            .await
            .unwrap();
        rt.catalog
            .update_collection(
                col.summary.id,
                UpdateCollectionInput {
                    monitored: Some(true),
                    library_id: Some(Some(lib.id)),
                    root_folder_id: Some(Some(lib.root_folders[0].id)),
                    quality_profile_id: None,
                    minimum_availability: Some(MinimumAvailability::Released),
                    search_on_add: Some(true),
                },
            )
            .await
            .unwrap();

        // Enable read_only_mode first: target is created, but NO target_search job enqueued!
        let mm_cfg = MediaManagementConfig {
            read_only_mode: true,
            ..Default::default()
        };
        save_media_management_config(&rt.config_store, mm_cfg)
            .await
            .unwrap();

        let out1 = run_job_sync(&rt, JOB_COLLECTION_SYNC, json!({})).await;
        assert_eq!(out1["added_movies"], 1);
        assert_eq!(out1["searches_enqueued"], 0);

        // Verify Part One was created with SourceKind::Collection, Part Two & Three skipped
        let targets = version_targets::Entity::find()
            .all(db.read().conn())
            .await
            .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].source_kind, SourceKind::Collection.as_str());
        assert!(rt
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, "202")
            .await
            .unwrap()
            .is_none());
        assert!(rt
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, "203")
            .await
            .unwrap()
            .is_none());
        let search_jobs = jobs_entity::Entity::find()
            .filter(jobs_entity::Column::Kind.eq(JOB_TARGET_SEARCH))
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(search_jobs.is_empty());

        // Second sync run: standalone movie 100 MUST NOT be re-queried (expect(1) above enforces this!)
        let out2 = run_job_sync(&rt, JOB_COLLECTION_SYNC, json!({})).await;
        assert_eq!(out2["added_movies"], 0);
    }

    #[tokio::test]
    async fn metadata_refresh_rotates_failing_items_to_back_via_failed_at() {
        let server = MockServer::start().await;

        // Movie 1 returns 404 (permanent failure, no retry sleep); Movie 2 returns 200 (succeeds)
        Mock::given(method("GET"))
            .and(path("/movie/1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/movie/2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 2,
                "title": "Healthy Movie",
                "release_date": "2024-01-01",
                "status": "Released"
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let rt = Arc::new(AppRuntime::new(
            db.clone(),
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: server.uri(),
                    ..Default::default()
                },
                tmdb_api_key: Some("test-key".to_string()),
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
            })
            .await
            .unwrap();

        let bad = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: "Bad Movie".to_string(),
                year: Some(2020),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "1".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();
        let good = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: "Healthy Movie".to_string(),
                year: Some(2024),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "2".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        // Run 1 with limit=1 picks Bad Movie (lower ID), which fails and stamps metadata_refresh_failed_at
        let out1 = run_job_sync(&rt, JOB_METADATA_REFRESH, json!({ "limit": 1 })).await;
        assert_eq!(out1["failed"], 1);
        assert_eq!(out1["refreshed"], 0);

        let bad_row = media_items::Entity::find_by_id(bad.id.as_i64())
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(bad_row.metadata_refresh_failed_at.is_some());

        // Run 2 with limit=1 MUST pick Healthy Movie instead of starving on Bad Movie!
        let out2 = run_job_sync(&rt, JOB_METADATA_REFRESH, json!({ "limit": 1 })).await;
        assert_eq!(out2["refreshed"], 1);
        assert_eq!(out2["failed"], 0);

        let good_row = media_items::Entity::find_by_id(good.id.as_i64())
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(good_row.last_metadata_sync_at.is_some());
        assert!(good_row.metadata_refresh_failed_at.is_none());
    }
}
