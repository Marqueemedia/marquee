//! Background job handlers for RSS sync, target search, missing/upgrade sweep, CDH, delayed grabs, and Prowlarr sync.
//!
//! Owns `RssSyncJobHandler`, `TargetSearchJobHandler`, `MissingUpgradeSweepJobHandler`,
//! `CdhJobHandler`, `ProcessDelayedGrabsJobHandler`, and `ProwlarrSyncJobHandler`.
//! Does *not* own underlying search, grab, or CDH logic (`acquisition::search`, `grab`, `cdh::cycle`).
//! Invariants: respects `ctx.cancel` across every step and reports incremental job progress.

use std::collections::HashSet;
use std::path::PathBuf;

use async_trait::async_trait;
use marquee_domain::{LibraryId, MediaType, VersionTargetId};
use serde_json::{Value, json};

use crate::acquisition::{DownloadedPathScanRequest, SweepSummary};
use crate::importer::ImportMode;
use crate::jobs::{JobContext, JobHandler};
use crate::read_models::WantedFilter;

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

fn parse_i64_value(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn parse_i32_value(v: &Value) -> Option<i32> {
    parse_i64_value(v).and_then(|n| i32::try_from(n).ok())
}

#[derive(Debug, Clone, Copy)]
struct TargetSearchSpec {
    target_id: VersionTargetId,
    season: Option<i32>,
    episode: Option<i32>,
}

fn parse_target_search_specs(payload: &Value) -> Result<Vec<TargetSearchSpec>, anyhow::Error> {
    let default_season = payload.get("season").and_then(parse_i32_value);
    let default_episode = payload.get("episode").and_then(parse_i32_value);

    if let Some(arr) = payload.get("search_targets").and_then(Value::as_array) {
        let mut specs = Vec::with_capacity(arr.len());
        for entry in arr {
            let Some(raw_tid) = entry.get("version_target_id").and_then(parse_i64_value) else {
                continue;
            };
            if raw_tid <= 0 {
                continue;
            }
            let season = entry
                .get("season")
                .and_then(parse_i32_value)
                .or(default_season);
            let episode = entry
                .get("episode")
                .and_then(parse_i32_value)
                .or(default_episode);
            specs.push(TargetSearchSpec {
                target_id: VersionTargetId::new(raw_tid),
                season,
                episode,
            });
        }
        if !specs.is_empty() {
            return Ok(specs);
        }
    }

    if let Some(arr) = payload.get("version_target_ids").and_then(Value::as_array) {
        let mut seen = HashSet::new();
        let mut specs = Vec::with_capacity(arr.len());
        for val in arr {
            let Some(raw_tid) = parse_i64_value(val) else {
                continue;
            };
            if raw_tid <= 0 || !seen.insert(raw_tid) {
                continue;
            }
            specs.push(TargetSearchSpec {
                target_id: VersionTargetId::new(raw_tid),
                season: default_season,
                episode: default_episode,
            });
        }
        if !specs.is_empty() {
            return Ok(specs);
        }
    }

    let raw_target_id = payload
        .get("version_target_id")
        .and_then(parse_i64_value)
        .filter(|id| *id > 0)
        .ok_or_else(|| anyhow::anyhow!("target_search payload missing version_target_id"))?;
    Ok(vec![TargetSearchSpec {
        target_id: VersionTargetId::new(raw_target_id),
        season: default_season,
        episode: default_episode,
    }])
}

async fn run_single_target_search(
    ctx: &JobContext,
    spec: TargetSearchSpec,
    step_base: i32,
    total_steps: i32,
) -> Result<(String, Value, usize, usize, usize), anyhow::Error> {
    if ctx.cancel.is_cancelled() {
        anyhow::bail!("Target search cancelled");
    }

    let target = ctx.runtime.targets.get_target(spec.target_id).await?;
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
                step_base,
                total_steps,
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
                version_target_id = %spec.target_id,
                error = %err,
                "target_search metadata refresh failed; continuing with search"
            );
        }
    }

    if ctx.cancel.is_cancelled() {
        anyhow::bail!("Target search cancelled");
    }

    let _ = ctx
        .report_progress(
            step_base + 1,
            total_steps,
            Some(format!("Searching indexers for {}", item.title)),
        )
        .await;

    let outcome = tokio::select! {
        _ = ctx.cancel.cancelled() => anyhow::bail!("Target search cancelled"),
        r = ctx
            .runtime
            .acquisition
            .auto_search_and_grab_detailed(spec.target_id, spec.season, spec.episode) => r?,
    };
    let acceptable = outcome.search.releases.iter().filter(|r| r.accepted).count();
    let releases_found = outcome.search.releases.len();
    let message = if outcome.grabbed > 0 {
        format!(
            "Grabbed {} release(s) for {} ({} acceptable of {})",
            outcome.grabbed, item.title, acceptable, releases_found
        )
    } else if outcome.delayed > 0 {
        format!(
            "Held {} release(s) in delay profile for {}",
            outcome.delayed, item.title
        )
    } else {
        format!(
            "Searched {} indexer(s) for {}: {} acceptable of {} release(s)",
            outcome.search.indexers_queried, item.title, acceptable, releases_found
        )
    };

    let result_json = json!({
        "version_target_id": spec.target_id,
        "season": spec.season,
        "episode": spec.episode,
        "indexers_queried": outcome.search.indexers_queried,
        "releases_found": releases_found,
        "acceptable_releases": acceptable,
        "grabbed": outcome.grabbed,
        "delayed": outcome.delayed,
        "indexer_errors": outcome.search.indexer_errors,
        "grab_errors": outcome.grab_errors,
        "message": message,
    });

    Ok((
        message,
        result_json,
        outcome.grabbed,
        outcome.delayed,
        releases_found,
    ))
}

pub struct TargetSearchJobHandler;
#[async_trait]
impl JobHandler for TargetSearchJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if ctx.cancel.is_cancelled() {
            anyhow::bail!("Target search cancelled");
        }
        let specs = parse_target_search_specs(&ctx.payload)?;
        if specs.len() == 1 {
            let (message, result_json, _, _, _) =
                run_single_target_search(&ctx, specs[0], 0, 2).await?;
            let _ = ctx.report_progress(2, 2, Some(message)).await;
            return Ok(Some(result_json));
        }

        let total_steps = i32::try_from(specs.len().saturating_mul(2)).unwrap_or(i32::MAX);
        let mut total_grabbed = 0usize;
        let mut total_delayed = 0usize;
        let mut total_releases = 0usize;
        let mut targets_searched = 0usize;
        let mut results = Vec::with_capacity(specs.len());
        let mut errors = Vec::new();
        let pace = ctx.runtime.acquisition.recommended_bulk_search_pace().await;
        let max_concurrent_cap = ctx
            .runtime
            .settings
            .get_automation()
            .await
            .ok()
            .map(|a| a.max_concurrent_downloads)
            .filter(|&cap| cap > 0)
            .and_then(|cap| u64::try_from(cap).ok());
        let mut stopped_early_reason: Option<String> = None;

        for (idx, spec) in specs.iter().copied().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Target search cancelled");
            }
            if let Some(cap) = max_concurrent_cap {
                let active = ctx
                    .runtime
                    .acquisition
                    .active_download_count()
                    .await
                    .unwrap_or(0);
                if active >= cap {
                    stopped_early_reason = Some(format!(
                        "maximum concurrent downloads limit reached ({active}/{cap})"
                    ));
                    break;
                }
            }
            if idx > 0 && !pace.is_zero() {
                tokio::select! {
                    _ = ctx.cancel.cancelled() => anyhow::bail!("Target search cancelled"),
                    _ = tokio::time::sleep(pace) => {}
                }
            }
            let step_base = i32::try_from(idx.saturating_mul(2)).unwrap_or(i32::MAX - 2);
            match run_single_target_search(&ctx, spec, step_base, total_steps).await {
                Ok((_, res_json, grabbed, delayed, releases_found)) => {
                    targets_searched += 1;
                    total_grabbed += grabbed;
                    total_delayed += delayed;
                    total_releases += releases_found;
                    results.push(res_json);
                }
                Err(err) => {
                    if ctx.cancel.is_cancelled() {
                        return Err(err);
                    }
                    errors.push(format!("Target {}: {err}", spec.target_id));
                }
            }
        }

        if targets_searched == 0 && !errors.is_empty() && stopped_early_reason.is_none() {
            let first = errors.first().map(String::as_str).unwrap_or("unknown error");
            anyhow::bail!("All {} target search(es) failed ({first})", errors.len());
        }

        let error_suffix = if errors.is_empty() {
            String::new()
        } else {
            let first = errors.first().map(String::as_str).unwrap_or("error");
            format!("; {} failed ({first})", errors.len())
        };

        let message = if let Some(ref reason) = stopped_early_reason {
            format!(
                "Searched {targets_searched}/{} target(s): {total_grabbed} grabbed, {total_delayed} delayed{error_suffix} (stopped early: {reason})",
                specs.len()
            )
        } else {
            format!(
                "Searched {targets_searched} target(s): {total_grabbed} grabbed, {total_delayed} delayed ({total_releases} release(s) found){error_suffix}"
            )
        };
        let _ = ctx
            .report_progress(total_steps, total_steps, Some(message.clone()))
            .await;

        Ok(Some(json!({
            "targets_searched": targets_searched,
            "targets_requested": specs.len(),
            "releases_found": total_releases,
            "grabbed": total_grabbed,
            "delayed": total_delayed,
            "stopped_early_reason": stopped_early_reason,
            "errors": errors,
            "results": results,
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
        let library_id = ctx
            .payload
            .get("library_id")
            .and_then(parse_i64_value)
            .filter(|id| *id > 0)
            .map(LibraryId::new);
        let media_types: Option<Vec<MediaType>> = ctx
            .payload
            .get("media_types")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|s| s.parse::<MediaType>().ok())
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());
        let sweep_mode = ctx
            .payload
            .get("sweep_mode")
            .and_then(Value::as_str)
            .map(str::trim);

        ctx.report_progress(0, 1, Some("Sweeping missing/cutoff targets".to_string()))
            .await?;

        let summary = if library_id.is_some() || media_types.is_some() || sweep_mode.is_some() {
            if ctx
                .runtime
                .importer
                .get_media_management_config()
                .await?
                .read_only_mode
            {
                SweepSummary::default()
            } else {
                let page_size = Some(u64::try_from(max_targets.clamp(1, 200)).unwrap_or(25));
                let filter = WantedFilter {
                    library_id,
                    media_type: None,
                    media_types,
                    include_unreleased: false,
                    page: Some(1),
                    page_size,
                };
                let mut target_ids: Vec<VersionTargetId> = Vec::new();
                let mut seen = HashSet::new();
                if sweep_mode != Some("cutoff")
                    && let Ok(missing) = ctx.runtime.read_models.wanted_missing(filter.clone()).await
                {
                    for item in missing.items {
                        if seen.insert(item.version_target_id) {
                            target_ids.push(item.version_target_id);
                        }
                    }
                }
                if sweep_mode != Some("missing")
                    && let Ok(cutoff) = ctx.runtime.read_models.wanted_cutoff(filter).await
                {
                    for item in cutoff.items {
                        if seen.insert(item.version_target_id) {
                            target_ids.push(item.version_target_id);
                        }
                    }
                }
                target_ids.truncate(max_targets.max(1));

                let mut summary = SweepSummary {
                    targets_checked: target_ids.len(),
                    ..Default::default()
                };
                let pace = if target_ids.len() > 1 {
                    ctx.runtime.acquisition.recommended_bulk_search_pace().await
                } else {
                    std::time::Duration::ZERO
                };
                let max_concurrent_cap = ctx
                    .runtime
                    .settings
                    .get_automation()
                    .await
                    .ok()
                    .map(|a| a.max_concurrent_downloads)
                    .filter(|&cap| cap > 0)
                    .and_then(|cap| u64::try_from(cap).ok());
                for (idx, tid) in target_ids.into_iter().enumerate() {
                    if ctx.cancel.is_cancelled() {
                        anyhow::bail!("Sweep cancelled");
                    }
                    if let Some(cap) = max_concurrent_cap
                        && ctx
                            .runtime
                            .acquisition
                            .active_download_count()
                            .await
                            .unwrap_or(0)
                            >= cap
                    {
                        break;
                    }
                    if idx > 0 && !pace.is_zero() {
                        tokio::select! {
                            _ = ctx.cancel.cancelled() => anyhow::bail!("Sweep cancelled"),
                            _ = tokio::time::sleep(pace) => {}
                        }
                    }
                    summary.searches_run += 1;
                    match ctx
                        .runtime
                        .acquisition
                        .auto_search_and_grab_detailed(tid, None, None)
                        .await
                    {
                        Ok(outcome) => {
                            summary.grabs_triggered += outcome.grabbed;
                            summary.delayed_grabs += outcome.delayed;
                            summary.errors.extend(outcome.grab_errors);
                        }
                        Err(err) => {
                            summary.errors.push(format!("Target {tid}: {err}"));
                        }
                    }
                }
                summary
            }
        } else {
            ctx.runtime
                .acquisition
                .missing_upgrade_sweep(max_targets, ctx.cancel.clone())
                .await?
        };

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
        if let Some(raw_scan_path) = ctx
            .payload
            .get("scan_path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let download_client_id = ctx
                .payload
                .get("download_client_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let import_mode = match ctx
                .payload
                .get("import_mode")
                .and_then(Value::as_str)
                .unwrap_or("auto")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "move" => ImportMode::Move,
                "copy" => ImportMode::Copy,
                _ => ImportMode::Auto,
            };
            let media_types = match ctx
                .payload
                .get("arr_command")
                .and_then(Value::as_str)
                .map(str::trim)
            {
                Some("DownloadedMoviesScan") => vec![MediaType::Movie],
                Some("DownloadedEpisodesScan") => vec![MediaType::Series, MediaType::Anime],
                _ => match ctx.payload.get("arr_scope").and_then(Value::as_str) {
                    Some("radarr") => vec![MediaType::Movie],
                    Some("sonarr") => vec![MediaType::Series, MediaType::Anime],
                    _ => vec![MediaType::Movie, MediaType::Series, MediaType::Anime],
                },
            };
            let library_id = ctx
                .payload
                .get("library_id")
                .and_then(parse_i64_value)
                .filter(|id| *id > 0)
                .map(LibraryId::new);

            ctx.report_progress(
                0,
                1,
                Some(format!("Scanning completed download path '{raw_scan_path}'")),
            )
            .await?;
            let summary = ctx
                .runtime
                .acquisition
                .process_downloaded_path_scan(
                    DownloadedPathScanRequest {
                        scan_path: PathBuf::from(raw_scan_path),
                        download_client_id,
                        import_mode,
                        media_types,
                        library_id,
                    },
                    ctx.cancel.clone(),
                )
                .await?;
            let summary_msg = format!(
                "Path-scoped CDH imported {}, needs_manual {}, failed {}, errors {}",
                summary.imported,
                summary.needs_manual,
                summary.failed,
                summary.errors.len()
            );
            ctx.report_progress(1, 1, Some(summary_msg.clone())).await?;
            return Ok(Some(json!({
                "summary": summary,
                "message": summary_msg,
            })));
        }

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
