use async_trait::async_trait;
use marquee_domain::VersionTargetId;
use serde_json::{Value, json};

use crate::jobs::{JobContext, JobHandler};

pub struct RssSyncJobHandler;
#[async_trait]
impl JobHandler for RssSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        ctx.report_progress(0, 1, Some("Running RSS sync".to_string()))
            .await?;
        let summary = ctx.runtime.acquisition.rss_sync(ctx.cancel.clone()).await?;
        ctx.report_progress(
            1,
            1,
            Some(format!(
                "RSS sync finished ({} polled, {} grabbed, {} delayed)",
                summary.indexers_polled, summary.grabs_triggered, summary.delayed_grabs
            )),
        )
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!("RSS sync polled {} indexer(s)", summary.indexers_polled),
        })))
    }
}

pub struct TargetSearchJobHandler;
#[async_trait]
impl JobHandler for TargetSearchJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Target search cancelled");
        }
        let raw_target_id = ctx
            .payload
            .get("version_target_id")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .ok_or_else(|| anyhow::anyhow!("target_search payload missing version_target_id"))?;
        let target_id = VersionTargetId::new(raw_target_id);
        let season = ctx
            .payload
            .get("season")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let episode = ctx
            .payload
            .get("episode")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());

        let target = ctx.runtime.targets.get_target(target_id).await?;
        let item = ctx
            .runtime
            .catalog
            .get_item(target.summary.media_item_id)
            .await?;

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Target search cancelled");
        }

        // Populate TMDB metadata (imdb_id, runtime, collection, TV seasons/episodes) if not synced yet.
        if item.last_metadata_sync_at.is_none()
            && let Ok(tmdb) = ctx.runtime.settings.tmdb_client().await
        {
            let _ = ctx
                .report_progress(
                    0,
                    2,
                    Some(format!("Syncing TMDB metadata for {}", item.title)),
                )
                .await;
            let meta_res = tokio::select! {
                _ = ctx.cancel.cancelled() => anyhow::bail!("Target search cancelled"),
                r = ctx.runtime.catalog.refresh_metadata_with_tmdb(item.id, &tmdb, None) => r,
            };
            if let Err(err) = meta_res {
                tracing::warn!(
                    media_item_id = %item.id,
                    version_target_id = %target_id,
                    error = %err,
                    "target_search metadata refresh failed; continuing with search"
                );
            }
        }

        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Target search cancelled");
        }

        let _ = ctx
            .report_progress(1, 2, Some(format!("Searching indexers for {}", item.title)))
            .await;

        let outcome = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Target search cancelled"),
            r = ctx.runtime.acquisition.auto_search_and_grab_detailed(target_id, season, episode) => r?,
        };
        let acceptable = outcome.search.releases.iter().filter(|r| r.accepted).count();
        let message = if outcome.grabbed > 0 {
            format!(
                "Grabbed {} release(s) for {} ({} acceptable of {})",
                outcome.grabbed,
                item.title,
                acceptable,
                outcome.search.releases.len()
            )
        } else if outcome.delayed > 0 {
            format!(
                "Held {} release(s) in delay profile for {}",
                outcome.delayed, item.title
            )
        } else {
            format!(
                "Searched {} indexer(s) for {}: {} acceptable of {} release(s)",
                outcome.search.indexers_queried,
                item.title,
                acceptable,
                outcome.search.releases.len()
            )
        };

        let _ = ctx.report_progress(2, 2, Some(message.clone())).await;

        Ok(Some(json!({
            "version_target_id": target_id,
            "indexers_queried": outcome.search.indexers_queried,
            "releases_found": outcome.search.releases.len(),
            "acceptable_releases": acceptable,
            "grabbed": outcome.grabbed,
            "delayed": outcome.delayed,
            "indexer_errors": outcome.search.indexer_errors,
            "grab_errors": outcome.grab_errors,
            "message": message,
        })))
    }
}

pub struct MissingUpgradeSweepJobHandler;
#[async_trait]
impl JobHandler for MissingUpgradeSweepJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let max_targets = ctx
            .payload
            .get("max_targets")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(25);
        ctx.report_progress(0, 1, Some("Sweeping missing/cutoff targets".to_string()))
            .await?;
        let summary = ctx
            .runtime
            .acquisition
            .missing_upgrade_sweep(max_targets, ctx.cancel.clone())
            .await?;
        ctx.report_progress(
            1,
            1,
            Some(format!(
                "Sweep checked {} target(s), {} grabbed",
                summary.targets_checked, summary.grabs_triggered
            )),
        )
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!("Swept {} target(s)", summary.targets_checked),
        })))
    }
}

pub struct CdhJobHandler;
#[async_trait]
impl JobHandler for CdhJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        ctx.report_progress(0, 1, Some("Checking completed downloads".to_string()))
            .await?;
        let summary = ctx
            .runtime
            .acquisition
            .process_completed_downloads(ctx.cancel.clone())
            .await?;
        let summary_msg = format!(
            "CDH checked {} tracked, imported {}, needs_manual {}, failed {}, errors {}",
            summary.tracked_checked,
            summary.imported,
            summary.needs_manual,
            summary.failed,
            summary.errors.len()
        );
        ctx.report_progress(1, 1, Some(summary_msg.clone())).await?;
        Ok(Some(json!({
            "summary": summary,
            "message": summary_msg,
        })))
    }
}

pub struct ProcessDelayedGrabsJobHandler;
#[async_trait]
impl JobHandler for ProcessDelayedGrabsJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Process delayed grabs cancelled");
        }
        ctx.report_progress(0, 1, Some("Processing due delayed grabs".to_string()))
            .await?;
        let summary = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Process delayed grabs cancelled"),
            r = ctx.runtime.acquisition.process_due_delayed_grabs() => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Process delayed grabs cancelled");
        }
        ctx.report_progress(
            1,
            1,
            Some(format!(
                "Processed {} delayed grab(s): {} grabbed",
                summary.checked, summary.grabbed
            )),
        )
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!("Processed {} delayed grab(s)", summary.checked),
        })))
    }
}

pub struct ProwlarrSyncJobHandler;
#[async_trait]
impl JobHandler for ProwlarrSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Prowlarr sync cancelled");
        }
        let cfg = ctx.runtime.acquisition.get_prowlarr_config().await?;
        if !cfg.has_api_key || cfg.base_url.trim().is_empty() {
            return Ok(Some(json!({
                "skipped": true,
                "message": "Prowlarr sync skipped (not configured)",
            })));
        }
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Prowlarr sync cancelled");
        }
        ctx.report_progress(
            0,
            1,
            Some("Syncing indexers & clients from Prowlarr".to_string()),
        )
        .await?;
        let sync_indexers = ctx.payload.get("sync_indexers").and_then(Value::as_bool);
        let sync_download_clients = ctx
            .payload
            .get("sync_download_clients")
            .and_then(Value::as_bool);
        let summary = tokio::select! {
            _ = ctx.cancel.cancelled() => anyhow::bail!("Prowlarr sync cancelled"),
            r = ctx.runtime.acquisition.sync_prowlarr(None, None, sync_indexers, sync_download_clients) => r?,
        };
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Prowlarr sync cancelled");
        }
        tracing::info!(
            indexers_created = summary.indexers_created,
            indexers_updated = summary.indexers_updated,
            clients_created = summary.download_clients_created,
            clients_updated = summary.download_clients_updated,
            "completed scheduled Prowlarr sync"
        );
        ctx.report_progress(
            1,
            1,
            Some(format!(
                "Prowlarr sync finished (+{} / ~{} indexers, +{} / ~{} clients)",
                summary.indexers_created,
                summary.indexers_updated,
                summary.download_clients_created,
                summary.download_clients_updated
            )),
        )
        .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Prowlarr synced {} indexer(s)",
                summary.indexers_created + summary.indexers_updated
            ),
        })))
    }
}
