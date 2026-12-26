//! Scheduled and on-demand job handler for `profile_sync` (TRaSH Guides / Profilarr).
//!
//! Owns `ProfileSyncJobHandler`, running remote HTTP fetches outside DB write transactions and
//! delegating persistence to `QualityService::apply_sync_bundle`. Does *not* own sync-source CRUD
//! (`sync::sources`) or transactional upsert helpers (`sync::apply`).
//! Invariant: redacts all error strings with `redact_secrets_in_text` before logging or storing in jobs.

use async_trait::async_trait;
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::quality_sync::QualitySyncClient;
use serde_json::json;

use crate::jobs::{JobContext, JobHandler};
use crate::quality::types::ProfileSyncSourceView;

pub struct ProfileSyncJobHandler;

#[async_trait]
impl JobHandler for ProfileSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<serde_json::Value>, anyhow::Error> {
        let single_id = ctx
            .payload
            .get("sync_source_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()));

        let all_sources = ctx.runtime.quality.list_sync_sources().await?;
        let targets: Vec<ProfileSyncSourceView> = if let Some(id) = single_id {
            all_sources
                .into_iter()
                .filter(|s| s.id.as_i64() == id)
                .collect()
        } else {
            all_sources.into_iter().filter(|s| s.enabled).collect()
        };

        if targets.is_empty() {
            return Ok(Some(json!({
                "sources_synced": 0,
                "message": "No enabled profile sync sources to sync",
            })));
        }

        let github_token = ctx
            .runtime
            .quality
            .get_quality_github_token()
            .await
            .ok()
            .flatten();
        let client = QualitySyncClient::new(ctx.runtime.http_factory.clone())
            .with_resilience(ctx.runtime.http_resilience.clone())
            .with_github_token(github_token);
        let total = i32::try_from(targets.len()).unwrap_or(i32::MAX);
        let mut synced = 0usize;
        let mut skipped_not_modified = 0usize;
        let mut formats_total = 0usize;
        let mut profiles_total = 0usize;
        let mut errors: Vec<String> = Vec::new();

        for (idx, src) in targets.into_iter().enumerate() {
            if ctx.cancel.is_cancelled() {
                anyhow::bail!("Profile sync cancelled");
            }
            let cur = i32::try_from(idx).unwrap_or(i32::MAX);
            let _ = ctx
                .report_progress(
                    cur,
                    total,
                    Some(format!("Syncing profile source '{}'", src.name)),
                )
                .await;

            match client
                .fetch_sync_bundle(
                    &src.kind,
                    &src.repo_url,
                    &src.branch,
                    &src.media_type,
                    &src.selected_profiles,
                    src.last_etag.as_deref(),
                )
                .await
            {
                Ok(bundle) => match ctx
                    .runtime
                    .quality
                    .apply_sync_bundle(Some(src.id), &bundle)
                    .await
                {
                    Ok(summary) => {
                        synced += 1;
                        if bundle.skipped_not_modified {
                            skipped_not_modified += 1;
                        }
                        formats_total += summary.custom_formats_upserted;
                        profiles_total += summary.profiles_upserted;
                        tracing::info!(
                            source_id = %src.id,
                            source = %src.name,
                            skipped_not_modified = bundle.skipped_not_modified,
                            formats = summary.custom_formats_upserted,
                            profiles = summary.profiles_upserted,
                            "synced profile source"
                        );
                    }
                    Err(err) => {
                        let safe_err = redact_secrets_in_text(&err.to_string());
                        ctx.runtime
                            .quality
                            .record_sync_source_error(src.id, &safe_err)
                            .await;
                        tracing::warn!(source = %src.name, error = %safe_err, "failed applying sync bundle");
                        errors.push(format!("{}: {safe_err}", src.name));
                    }
                },
                Err(err) => {
                    let safe_err = redact_secrets_in_text(&err.to_string());
                    ctx.runtime
                        .quality
                        .record_sync_source_error(src.id, &safe_err)
                        .await;
                    tracing::warn!(source = %src.name, error = %safe_err, "failed fetching sync bundle");
                    errors.push(format!("{}: {safe_err}", src.name));
                }
            }
        }

        let _ = ctx
            .report_progress(
                total,
                total,
                Some(format!(
                    "Profile sync finished ({synced} source(s), {formats_total} format(s), {profiles_total} profile(s))"
                )),
            )
            .await;

        if synced == 0 && !errors.is_empty() {
            anyhow::bail!("Profile sync failed: {}", errors.join("; "));
        }

        Ok(Some(json!({
            "sources_synced": synced,
            "skipped_not_modified": skipped_not_modified,
            "custom_formats_upserted": formats_total,
            "profiles_upserted": profiles_total,
            "errors": errors,
            "message": format!("Synced {synced} profile source(s)"),
        })))
    }
}
