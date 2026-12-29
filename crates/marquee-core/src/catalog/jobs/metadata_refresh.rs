//! Scheduled `metadata_refresh` job handler with incremental TVDB `/updates` priority boosting.
//!
//! Owns `MetadataRefreshJobHandler`, portable priority ordering across SQLite/PostgreSQL, and
//! watermark advancement guards. Does *not* own single-item refresh logic (`catalog::refresh`).
//! Invariant: advances `tvdb:last_updates_sync_unix` only when both series and episode update
//! polls succeed untruncated and no boosted item failed or was cancelled.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use marquee_db::entities::{media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType};
use sea_orm::sea_query::{CaseStatement, Expr, ExprTrait, Order, Query};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use serde_json::{Value, json};

use crate::http_cache::{load_cached_etag, store_cached_etag};
use crate::jobs::{JobContext, JobHandler};

const CACHE_KEY_TVDB_UPDATES_CURSOR: &str = "tvdb:last_updates_sync_unix";
const TVDB_UPDATES_MAX_AGE_SECS: i64 = 14 * 24 * 3600;
/// Quantize TVDB `/updates?since=...` timestamps to 15-minute UTC boundaries so caching relays
/// can share `/v4/updates` CDN responses across instances without missing any updates.
const TVDB_UPDATES_BUCKET_SECS: i64 = 15 * 60;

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

        if let Some(ov) = ctx.payload.get("post_refresh_season_overrides")
            && let (Some(mid), Some(tid)) = (
                ov.get("media_item_id").and_then(Value::as_i64),
                ov.get("version_target_id").and_then(Value::as_i64),
            )
        {
            let allow_enable_target = ov
                .get("allow_enable_target")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let overrides: Vec<(i32, bool)> = ov
                .get("overrides")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|pair| {
                            let p = pair.as_array()?;
                            let sn = i32::try_from(p.first()?.as_i64()?).ok()?;
                            let mon = p.get(1)?.as_bool()?;
                            Some((sn, mon))
                        })
                        .collect()
                })
                .unwrap_or_default();
            ctx.runtime
                .catalog
                .refresh_media_metadata(
                    MediaItemId::new(mid),
                    Some(&ctx.runtime.quality),
                    &ctx.runtime.settings,
                )
                .await?;
            let mut applied = 0usize;
            for (sn, s_mon) in overrides {
                if ctx
                    .runtime
                    .targets
                    .set_season_monitoring_with_parent_flag(
                        marquee_domain::VersionTargetId::new(tid),
                        sn,
                        s_mon,
                        allow_enable_target,
                    )
                    .await
                    .is_ok()
                {
                    applied += 1;
                }
            }
            return Ok(Some(json!({
                "refreshed": 1,
                "season_overrides_applied": applied,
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
        let mut prev_cursor_dt: Option<chrono::DateTime<chrono::FixedOffset>> = None;
        if let Some(ref tvdb) = tvdb_opt {
            let prev_cursor = load_cached_etag(&ctx.runtime.db, CACHE_KEY_TVDB_UPDATES_CURSOR)
                .await
                .ok()
                .flatten()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|&ts| ts > 0 && now_unix.saturating_sub(ts) <= TVDB_UPDATES_MAX_AGE_SECS);
            if let Some(since_ts) = prev_cursor {
                prev_cursor_dt = Utc
                    .timestamp_opt(since_ts, 0)
                    .single()
                    .map(|dt| dt.fixed_offset());
                let bucketed_since = since_ts - since_ts.rem_euclid(TVDB_UPDATES_BUCKET_SECS);
                let mut series_ok = false;
                let mut episodes_ok = false;
                let series_res = tokio::select! {
                    _ = ctx.cancel.cancelled() => anyhow::bail!("Metadata refresh cancelled"),
                    r = tvdb.series_updates_page(bucketed_since, 5) => r,
                };
                match series_res {
                    Ok(page) => {
                        for rec in page.records {
                            if let Ok(sid) = i32::try_from(rec.record_id) {
                                boosted_tvdb_ids.insert(sid);
                            }
                        }
                        series_ok = true;
                        if page.truncated {
                            boosted_truncated = true;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "TVDB /updates (series) check failed during metadata refresh (non-fatal)"
                        );
                    }
                }
                // TVDB `type=series` only reports series-level edits; also poll `type=episodes`
                // so episode-only additions/edits boost their parent `seriesId`.
                let episodes_res = tokio::select! {
                    _ = ctx.cancel.cancelled() => anyhow::bail!("Metadata refresh cancelled"),
                    r = tvdb.episode_updates_page(bucketed_since, 5) => r,
                };
                match episodes_res {
                    Ok(page) => {
                        for rec in page.records {
                            if let Some(sid) = rec.series_id {
                                boosted_tvdb_ids.insert(sid);
                            }
                        }
                        episodes_ok = true;
                        if page.truncated {
                            boosted_truncated = true;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(
                            error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                            "TVDB /updates (episodes) check failed during metadata refresh (non-fatal)"
                        );
                    }
                }
                // Require BOTH series and episode update polls to succeed before advancing cursor.
                tvdb_updates_ok = series_ok && episodes_ok;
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

            // Portable secondary rotation key across SQLite + PostgreSQL:
            // failed items rotate by oldest `metadata_refresh_failed_at`, healthy items by oldest
            // `last_metadata_sync_at` (with NULLs ordered first).
            let rotation_ts = CaseStatement::new()
                .case(
                    Expr::col((
                        media_items::Entity,
                        media_items::Column::MetadataRefreshFailedAt,
                    ))
                    .is_not_null(),
                    Expr::col((
                        media_items::Entity,
                        media_items::Column::MetadataRefreshFailedAt,
                    )),
                )
                .finally(Expr::col((
                    media_items::Entity,
                    media_items::Column::LastMetadataSyncAt,
                )));

            let mut stmt = Query::select();
            stmt.column((media_items::Entity, media_items::Column::Id))
                .column((media_items::Entity, media_items::Column::Title))
                .from(media_items::Entity)
                .and_where(Expr::exists(external_id_exists))
                .order_by_expr(refresh_priority.into(), Order::Asc)
                .order_by_expr(rotation_ts.into(), Order::Asc)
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
                // Skip items already synced since `prev_cursor_dt` and sort oldest-sync-first so
                // >limit TVDB update windows make forward progress instead of starving shows #201..N.
                if let Some(since_dt) = prev_cursor_dt {
                    boosted_models.retain(|m| m.last_metadata_sync_at.is_none_or(|ts| ts < since_dt));
                }
                boosted_models.sort_by_key(|m| {
                    (
                        m.metadata_refresh_failed_at.is_some(),
                        m.last_metadata_sync_at,
                        m.id,
                    )
                });
                let mut boosted_items: Vec<(MediaItemId, String)> = boosted_models
                    .into_iter()
                    .map(|m| (MediaItemId::new(m.id), m.title))
                    .collect();
                if boosted_items.len() > limit as usize {
                    boosted_truncated = true;
                }
                let boosted_selected: HashSet<i64> = boosted_items
                    .iter()
                    .take(limit as usize)
                    .map(|(id, _)| id.as_i64())
                    .collect();
                item_ids.retain(|(id, _)| !boosted_set.contains(&id.as_i64()));
                boosted_items.extend(item_ids);
                boosted_items.truncate(limit as usize);
                item_ids = boosted_items;
                let _ = boosted_selected;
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

        let mut boosted_failed = false;
        let boosted_track_set: HashSet<i64> = if boosted_tvdb_ids.is_empty() {
            HashSet::new()
        } else {
            item_ids.iter().map(|(id, _)| id.as_i64()).collect()
        };

        for (idx, (item_id, title)) in item_ids.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Metadata refresh cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(cur, total, Some(format!("Refreshing metadata: {title}")))
                .await;
            let refresh_res = tokio::select! {
                _ = ctx.cancel.cancelled() => anyhow::bail!("Metadata refresh cancelled"),
                r = ctx.runtime.catalog.refresh_media_metadata_if_modified(
                    item_id,
                    Some(&ctx.runtime.quality),
                    &ctx.runtime.settings,
                ) => r,
            };
            match refresh_res {
                Ok(true) => refreshed += 1,
                Ok(false) => not_modified += 1,
                Err(err) => {
                    failed += 1;
                    if boosted_track_set.contains(&item_id.as_i64()) {
                        boosted_failed = true;
                    }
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

        // Only advance the TVDB `/updates` cursor after the loop completes without cancellation,
        // truncation, or boosted-item failures so missed updates are never silently dropped.
        if tvdb_updates_ok && !boosted_truncated && !boosted_failed {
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
