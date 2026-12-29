//! Scheduled/on-demand catalog dataset sync job handlers (Fribb anime mappings & IMDb ratings).
//!
//! Owns [`AnimeMappingSyncJobHandler`] (`JOB_ANIME_MAPPING_SYNC`) and
//! [`ImdbRatingsSyncJobHandler`] (`JOB_IMDB_RATINGS_SYNC`), coordinating conditional-GET ETag
//! persistence via [`crate::http_cache`] and bulk catalog updates via [`crate::catalog::CatalogService`].
//! Does *not* own settings persistence (`crate::settings`) or catalog refreshes (`catalog::refresh`).

use async_trait::async_trait;
use chrono::Duration;
use marquee_integrations::metadata::{
    AnimeClient, DEFAULT_IMDB_RATINGS_URL, ImdbRatingsClient, ImdbRatingsSyncResult,
};
use serde_json::{Value, json};

use crate::http_cache::{load_cached_etag, store_cached_etag};
use crate::jobs::{JobContext, JobHandler};

pub const JOB_ANIME_MAPPING_SYNC: &str = "anime_mapping_sync";
pub const JOB_IMDB_RATINGS_SYNC: &str = "imdb_ratings_sync";

const CACHE_KEY_FRIBB_ANIME_MAPPINGS: &str = "anime:fribb_mappings";
const FRIBB_ETAG_TTL_DAYS: i64 = 30;
const CACHE_KEY_IMDB_RATINGS: &str = "imdb:title_ratings";
const IMDB_ETAG_TTL_DAYS: i64 = 14;

/// Scheduled/on-demand job handler for syncing Fribb anime ID mappings into `anime_id_mappings`.
pub struct AnimeMappingSyncJobHandler;

#[async_trait]
impl JobHandler for AnimeMappingSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Anime mapping sync cancelled");
        }
        let is_scheduled = ctx
            .payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        let is_library_trigger = ctx
            .payload
            .get("trigger")
            .and_then(Value::as_str)
            .is_some_and(|s| s == "anime_library_created");
        if is_scheduled || is_library_trigger {
            let meta = ctx.runtime.settings.get_metadata().await?;
            if !meta.settings.anime_mapping_sync_enabled {
                return Ok(Some(json!({
                    "status": "skipped_disabled",
                    "skipped": true,
                    "upserted": 0,
                    "message": "Anime mapping sync skipped (disabled in metadata settings)",
                })));
            }
        }
        let anime_client = AnimeClient::new(ctx.runtime.http_factory.clone(), "", "", "")?
            .with_resilience(ctx.runtime.http_resilience.clone());
        let cached_etag = load_cached_etag(&ctx.runtime.db, CACHE_KEY_FRIBB_ANIME_MAPPINGS)
            .await
            .unwrap_or(None);
        let sync_res = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Anime mapping sync cancelled"),
            r = anime_client.sync_fribb_index(cached_etag.as_deref()) => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Anime mapping sync cancelled");
        }
        match sync_res {
            marquee_integrations::metadata::FribbSyncResult::Updated {
                etag,
                total_parsed,
                skipped_malformed,
                indexed,
                index,
            } => {
                if index.entries().is_empty() {
                    tracing::warn!(
                        total_parsed,
                        skipped_malformed,
                        "skipping Fribb anime mapping replacement because upstream feed returned zero entries"
                    );
                    return Ok(Some(json!({
                        "status": "skipped_empty",
                        "total_parsed": total_parsed,
                        "skipped_malformed": skipped_malformed,
                        "indexed": indexed,
                        "upserted": 0,
                        "etag": etag,
                    })));
                }
                let count = ctx
                    .runtime
                    .catalog
                    .replace_fribb_mappings(index.entries())
                    .await?;
                if let Some(ref new_etag) = etag
                    && let Err(err) = store_cached_etag(
                        &ctx.runtime.db,
                        CACHE_KEY_FRIBB_ANIME_MAPPINGS,
                        new_etag,
                        Duration::days(FRIBB_ETAG_TTL_DAYS),
                    )
                    .await
                {
                    tracing::warn!(error = %err, "failed persisting Fribb anime mapping ETag");
                }
                Ok(Some(json!({
                    "status": "updated",
                    "total_parsed": total_parsed,
                    "skipped_malformed": skipped_malformed,
                    "indexed": indexed,
                    "upserted": count,
                    "etag": etag,
                })))
            }
            marquee_integrations::metadata::FribbSyncResult::SkippedNotModified => Ok(Some(json!({
                "status": "not_modified",
                "upserted": 0,
            }))),
        }
    }
}

/// Scheduled/on-demand job handler for syncing IMDb title ratings into `media_items.{imdb_rating, imdb_votes}`.
pub struct ImdbRatingsSyncJobHandler;

#[async_trait]
impl JobHandler for ImdbRatingsSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("IMDb ratings sync cancelled");
        }
        let is_scheduled = ctx
            .payload
            .get("schedule_task_key")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if is_scheduled {
            let meta = ctx.runtime.settings.get_metadata().await?;
            if !meta.settings.imdb_ratings_sync_enabled {
                return Ok(Some(json!({
                    "status": "skipped_disabled",
                    "skipped": true,
                    "updated": 0,
                    "message": "IMDb ratings sync skipped (disabled in metadata settings)",
                })));
            }
        }

        let (imdb_ids, has_unrated) = ctx.runtime.catalog.list_imdb_rating_targets().await?;
        if imdb_ids.is_empty() {
            return Ok(Some(json!({
                "status": "skipped_empty",
                "matched": 0,
                "updated": 0,
                "message": "No library titles with IMDb IDs to rate",
            })));
        }

        let _ = ctx
            .report_progress(
                0,
                2,
                Some(format!(
                    "Downloading IMDb ratings dataset for {} title(s)…",
                    imdb_ids.len()
                )),
            )
            .await;

        let dataset_url = ctx
            .payload
            .get("dataset_url")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_IMDB_RATINGS_URL);
        let client = ImdbRatingsClient::new(ctx.runtime.http_factory.clone(), dataset_url)?
            .with_resilience(ctx.runtime.http_resilience.clone());

        // Bypass cached ETag on manual runs or whenever newly added titles still lack an IMDb rating.
        let cached_etag = if is_scheduled && !has_unrated {
            load_cached_etag(&ctx.runtime.db, CACHE_KEY_IMDB_RATINGS)
                .await
                .unwrap_or(None)
        } else {
            None
        };

        let sync_res = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("IMDb ratings sync cancelled"),
            r = client.sync_ratings(&imdb_ids, cached_etag.as_deref()) => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("IMDb ratings sync cancelled");
        }

        match sync_res {
            ImdbRatingsSyncResult::NotModified => {
                let _ = ctx
                    .report_progress(2, 2, Some("IMDb ratings dataset unchanged".to_string()))
                    .await;
                Ok(Some(json!({
                    "status": "not_modified",
                    "matched": 0,
                    "updated": 0,
                })))
            }
            ImdbRatingsSyncResult::Updated {
                etag,
                total_rows,
                matched,
            } => {
                let _ = ctx
                    .report_progress(
                        1,
                        2,
                        Some(format!(
                            "Applying IMDb ratings to {} matched title(s)…",
                            matched.len()
                        )),
                    )
                    .await;
                let updated = ctx.runtime.catalog.apply_imdb_ratings(&matched).await?;
                if let Some(ref new_etag) = etag
                    && let Err(err) = store_cached_etag(
                        &ctx.runtime.db,
                        CACHE_KEY_IMDB_RATINGS,
                        new_etag,
                        Duration::days(IMDB_ETAG_TTL_DAYS),
                    )
                    .await
                {
                    tracing::warn!(error = %err, "failed persisting IMDb ratings ETag");
                }
                let msg = format!(
                    "Synced IMDb ratings: {} matched, {} updated",
                    matched.len(),
                    updated
                );
                let _ = ctx.report_progress(2, 2, Some(msg.clone())).await;
                Ok(Some(json!({
                    "status": "updated",
                    "total_rows": total_rows,
                    "matched": matched.len(),
                    "updated": updated,
                    "etag": etag,
                    "message": msg,
                })))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_domain::{JobState, QueueClass};
    use serde_json::{Value, json};

    use super::JOB_ANIME_MAPPING_SYNC;
    use crate::crypto::SecretKey;
    use crate::jobs::EnqueueJobRequest;
    use crate::runtime::AppRuntime;
    use crate::settings::{MetadataSettings, UpdateMetadataSettingsInput};

    #[tokio::test]
    async fn anime_mapping_sync_skips_scheduled_run_when_disabled() {
        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        let rt = Arc::new(AppRuntime::new(
            db,
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    anime_mapping_sync_enabled: false,
                    ..Default::default()
                },
                tmdb_api_key: None,
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
            })
            .await
            .unwrap();

        let enq = rt
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_ANIME_MAPPING_SYNC.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: None,
                priority: 10,
                payload: json!({ "schedule_task_key": "anime_mapping_sync" }),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        rt.jobs.dispatch_due_once(&rt).await.unwrap();

        let mut out = Value::Null;
        for _ in 0..50 {
            let view = rt.jobs.get(enq.job_id).await.unwrap();
            if view.state == JobState::Succeeded {
                out = view.result.unwrap_or(Value::Null);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(out["status"], "skipped_disabled");
        assert_eq!(out["skipped"], true);
    }
}
