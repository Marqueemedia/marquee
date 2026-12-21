//! Scheduled MDBList multi-source ratings sync job (`MdbListRatingsSyncJobHandler`).
//!
//! Owns candidate selection (prioritizing unrated then TTL-stale items) and `media_ratings`
//! upserts on `JOB_MDBLIST_RATINGS_SYNC`. Does *not* own MDBList HTTP transport (`marquee-integrations`)
//! or import list syncing (`import_lists/`).
//! Invariants: reserves `QUOTA_SAFETY_BUFFER` daily requests, stops on rate limits, and runs HTTP calls outside write TXs.

use std::collections::HashMap;
use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{media_external_ids, media_items, media_ratings};
use marquee_domain::MediaType;
use marquee_integrations::MdbListApiError;
use sea_orm::{
    ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set, sea_query::OnConflict,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};

pub const JOB_MDBLIST_RATINGS_SYNC: &str = "mdblist_ratings_sync";

/// Always preserve at least this many requests in the user's daily MDBList quota
/// for Import Lists and interactive connection tests.
const QUOTA_SAFETY_BUFFER: i64 = 100;

pub struct MdbListRatingsSyncJobHandler;

#[async_trait]
impl JobHandler for MdbListRatingsSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let meta = ctx.runtime.settings.get_metadata().await?;
        let is_scheduled = ctx
            .payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .is_some();
        if is_scheduled && !meta.settings.mdblist_ratings_sync_enabled {
            return Ok(Some(json!({ "skipped": "mdblist_ratings_sync_disabled" })));
        }
        if !meta.has_mdblist_api_key {
            return Ok(Some(json!({ "skipped": "mdblist_api_key_not_configured" })));
        }

        let client = ctx.runtime.settings.mdblist_client().await?;
        let user_info = client.get_user_info().await?;
        let configured_budget = i64::from(meta.settings.mdblist_daily_request_budget.clamp(50, 50_000));
        let effective_budget = match user_info.remaining_requests() {
            Some(rem) => configured_budget.min(rem.saturating_sub(QUOTA_SAFETY_BUFFER)).max(0),
            None => configured_budget,
        } as usize;

        if effective_budget == 0 {
            return Ok(Some(json!({
                "skipped": "daily_quota_buffer_reached",
                "remaining_quota": user_info.remaining_requests(),
            })));
        }

        let ttl_cutoff =
            Utc::now() - Duration::days(i64::from(meta.settings.mdblist_ratings_ttl_days.clamp(1, 90)));
        let targets = select_ratings_sync_candidates(
            &ctx.runtime.db,
            ttl_cutoff,
            effective_budget,
        )
        .await?;

        let total = targets.len();
        let mut fetched = 0usize;
        let mut updated_items = 0usize;
        let mut rate_limited = false;
        let mut errors = 0usize;

        for (media_item_id, media_type, tmdb_id) in targets {
            if ctx.cancel.is_cancelled() {
                break;
            }
            match client.get_media_info(media_type, tmdb_id).await {
                Ok(Some(info)) => {
                    fetched += 1;
                    if !info.ratings.is_empty() {
                        upsert_media_ratings(&ctx.runtime.db, media_item_id, &info.ratings).await?;
                        updated_items += 1;
                    }
                }
                Ok(None) => {
                    fetched += 1;
                }
                Err(err) => {
                    if err
                        .downcast_ref::<MdbListApiError>()
                        .is_some_and(MdbListApiError::is_rate_limited)
                    {
                        rate_limited = true;
                        break;
                    }
                    tracing::warn!(
                        media_item_id,
                        tmdb_id,
                        error = %err,
                        "MDBList ratings lookup failed"
                    );
                    errors += 1;
                }
            }
        }

        Ok(Some(json!({
            "candidates": total,
            "fetched": fetched,
            "updated_items": updated_items,
            "rate_limited": rate_limited,
            "errors": errors,
        })))
    }
}

async fn select_ratings_sync_candidates(
    db: &marquee_db::DbPools,
    ttl_cutoff: DateTime<Utc>,
    limit: usize,
) -> Result<Vec<(i64, MediaType, i32)>, CoreError> {
    let conn = db.read().conn();
    let items = media_items::Entity::find()
        .order_by_desc(media_items::Column::CreatedAt)
        .all(conn)
        .await?;
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
        .all(conn)
        .await?;
    let mut tmdb_by_item: HashMap<i64, i32> = HashMap::with_capacity(ext_rows.len());
    for r in ext_rows {
        if let Ok(tid) = r.external_id.trim().parse::<i32>()
            && tid > 0
        {
            tmdb_by_item.insert(r.media_item_id, tid);
        }
    }

    let rating_rows = media_ratings::Entity::find().all(conn).await?;
    let mut latest_fetch_by_item: HashMap<i64, DateTime<Utc>> = HashMap::new();
    for r in rating_rows {
        let ts = r.fetched_at.with_timezone(&Utc);
        latest_fetch_by_item
            .entry(r.media_item_id)
            .and_modify(|prev| {
                if ts > *prev {
                    *prev = ts;
                }
            })
            .or_insert(ts);
    }

    // Priority 1: never fetched (newest items first).
    // Priority 2: stale (`fetched_at < ttl_cutoff`, oldest fetched first).
    let mut unrated = Vec::new();
    let mut stale: Vec<(DateTime<Utc>, i64, MediaType, i32)> = Vec::new();
    for item in items {
        let Some(&tmdb_id) = tmdb_by_item.get(&item.id) else {
            continue;
        };
        let Ok(mt) = MediaType::from_str(&item.media_type) else {
            continue;
        };
        match latest_fetch_by_item.get(&item.id) {
            None => unrated.push((item.id, mt, tmdb_id)),
            Some(&last) if last < ttl_cutoff => stale.push((last, item.id, mt, tmdb_id)),
            Some(_) => {}
        }
    }
    stale.sort_by_key(|(ts, _, _, _)| *ts);

    let mut out = Vec::with_capacity(limit.min(unrated.len() + stale.len()));
    for entry in unrated {
        if out.len() >= limit {
            break;
        }
        out.push(entry);
    }
    for (_, id, mt, tmdb_id) in stale {
        if out.len() >= limit {
            break;
        }
        out.push((id, mt, tmdb_id));
    }
    Ok(out)
}

async fn upsert_media_ratings(
    db: &marquee_db::DbPools,
    media_item_id: i64,
    ratings: &[marquee_integrations::MdbListNormalizedRating],
) -> Result<(), CoreError> {
    let now = Utc::now().fixed_offset();
    let models: Vec<media_ratings::ActiveModel> = ratings
        .iter()
        .map(|r| media_ratings::ActiveModel {
            media_item_id: Set(media_item_id),
            source: Set(r.source.as_str().to_string()),
            score: Set(r.score),
            normalized_score: Set(r.normalized_score),
            votes: Set(r.votes),
            url: Set(r.url.clone()),
            fetched_at: Set(now),
            ..Default::default()
        })
        .collect();
    db.write_tx(|tx| {
        Box::pin(async move {
            for am in models {
                media_ratings::Entity::insert(am)
                    .on_conflict(
                        OnConflict::columns([
                            media_ratings::Column::MediaItemId,
                            media_ratings::Column::Source,
                        ])
                        .update_columns([
                            media_ratings::Column::Score,
                            media_ratings::Column::NormalizedScore,
                            media_ratings::Column::Votes,
                            media_ratings::Column::Url,
                            media_ratings::Column::FetchedAt,
                        ])
                        .to_owned(),
                    )
                    .exec(tx)
                    .await?;
            }
            Ok::<(), CoreError>(())
        })
    })
    .await
}

#[allow(dead_code)]
fn _cancel_unused_check(_c: &CancellationToken) {}
