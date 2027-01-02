//! Background job handler executing live Sonarr/Radarr Phase-1 migrations.
//!
//! Owns `ArrMigrationJobHandler`, orchestrating ephemeral credential checkout (RAII zeroize/evict),
//! read-only remote snapshot fetching, rule/naming commits, chunked catalog commits, guardrails,
//! and optional background `metadata_refresh` enqueueing.
//! Invariants: checks `ctx.cancel` between every stage/chunk, invalidates `QualityService`
//! ruleset cache after rule imports, and never includes secrets in job results or error strings.

use std::collections::HashMap;

use anyhow::{Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};

use marquee_domain::QueueClass;
use marquee_integrations::arr_import::{ArrFetchOptions, ArrHistoryWindow};

use crate::catalog::JOB_METADATA_REFRESH;
use crate::jobs::{EnqueueJobRequest, JobContext, JobHandler};

use super::commit_catalog::{
    ResolvedRootMapping, commit_collections, commit_exclusions_and_blocklist, commit_movies_chunk,
    commit_series_chunk, resolve_or_create_root_folders,
};
use super::commit_phase2::{
    commit_download_clients, commit_history_chunked, commit_import_lists, commit_indexers,
    commit_media_servers_and_notifications, link_release_profile_indexers,
};
use super::commit_rules::{apply_naming_and_management, commit_rules};
use super::{ArrMigrationJobPayload, ArrMigrationReport};

const MOVIES_CHUNK_SIZE: usize = 200;
const SERIES_CHUNK_SIZE: usize = 25;

pub struct ArrMigrationJobHandler;

#[async_trait]
impl JobHandler for ArrMigrationJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>> {
        let payload: ArrMigrationJobPayload = serde_json::from_value(ctx.payload.clone())
            .map_err(|e| anyhow::anyhow!("Invalid arr_migration payload: {e}"))?;

        let svc = &ctx.runtime.arr_migration;
        let Some((cred, _cred_guard)) = svc.take_ephemeral_creds(&payload.cred_id).await else {
            bail!(
                "Migration credentials are no longer available in memory (the server may have restarted). Please restart the migration wizard."
            );
        };

        let client = svc.build_client(&cred.base_url, cred.api_key, cred.allow_insecure_tls)?;
        let _ = ctx
            .report_progress(
                5,
                100,
                Some("Connecting to source server and fetching snapshot...".to_string()),
            )
            .await;

        let fetch_opts = ArrFetchOptions {
            include_download_clients: payload.scope.import_download_clients,
            include_indexers: payload.scope.import_indexers,
            include_notifications: payload.scope.import_media_servers
                || payload.scope.import_notifications,
            include_import_lists: payload.scope.import_import_lists,
            history_window: payload.scope.history_window,
        };
        let (prog_tx, mut prog_rx) = tokio::sync::mpsc::channel::<(i32, String)>(4);
        let snap = {
            let fetch_fut = client.fetch_core_snapshot_with_options(
                Some(payload.source_kind),
                &fetch_opts,
                &ctx.cancel,
                move |done, total| {
                    if total > 0 && (done == total || done.is_multiple_of(10)) {
                        let pct = (5 + ((done as f64 / total as f64) * 35.0) as i32).min(40);
                        let _ = prog_tx
                            .try_send((pct, format!("Fetching source catalog ({done}/{total})...")));
                    }
                },
            );
            tokio::pin!(fetch_fut);
            loop {
                tokio::select! {
                    res = &mut fetch_fut => break res?,
                    maybe_prog = prog_rx.recv() => {
                        if let Some((pct, msg)) = maybe_prog {
                            let _ = ctx.report_progress(pct, 100, Some(msg)).await;
                        }
                    }
                }
            }
        };

        if ctx.cancel.is_cancelled() {
            bail!("Arr migration cancelled before committing rules");
        }

        let mut report = ArrMigrationReport {
            source_kind: snap.source_kind.as_str().to_string(),
            instance_name: snap.status.instance_name.clone(),
            version: snap.status.version.clone(),
            warnings: snap.warnings.clone(),
            ..Default::default()
        };

        let _ = ctx
            .report_progress(
                45,
                100,
                Some("Importing tags, quality profiles, custom formats, and rules...".to_string()),
            )
            .await;
        let rules = commit_rules(
            &svc.db,
            &snap,
            payload.conflict_policy,
            &payload.scope,
            &mut report,
        )
        .await?;
        svc.quality.invalidate_ruleset();

        let ruleset = crate::quality::load_compiled_ruleset_from_db(svc.db.read().conn())
            .await
            .ok();
        let profiles_map: HashMap<i64, marquee_domain::quality::QualityProfile> = svc
            .quality
            .list_profiles()
            .await?
            .into_iter()
            .map(|pv| (pv.id.as_i64(), crate::quality::profile_view_to_domain(&pv)))
            .collect();

        apply_naming_and_management(
            &svc.db,
            &svc.config_store,
            &svc.settings,
            &svc.data_dir,
            &snap,
            payload.cutover_mode,
            payload.scope.import_naming_and_management,
            &mut report,
        )
        .await?;

        if ctx.cancel.is_cancelled() {
            bail!("Arr migration cancelled before committing catalog");
        }

        let mut media_id_map: HashMap<i64, i64> = HashMap::new();
        let mut target_id_map: HashMap<i64, i64> = HashMap::new();
        let mut ep_id_map: HashMap<i64, i64> = HashMap::new();
        let mut need_refresh_ids: Vec<i64> = Vec::new();
        let mut resolved_mappings: Vec<ResolvedRootMapping> = Vec::new();
        let mut exclusion_media_type: &'static str = if snap.source_kind.is_sonarr() {
            "series"
        } else {
            "movie"
        };

        if payload.scope.import_catalog_and_files
            || (payload.scope.import_import_lists && !payload.root_mappings.is_empty())
        {
            let _ = ctx
                .report_progress(
                    50,
                    100,
                    Some("Resolving root folders and collections...".to_string()),
                )
                .await;
            resolved_mappings =
                resolve_or_create_root_folders(&svc.db, &payload.root_mappings).await?;
        }

        if payload.scope.import_catalog_and_files {
            if snap.source_kind.is_sonarr()
                && !resolved_mappings.is_empty()
                && resolved_mappings
                    .iter()
                    .all(|m| m.library_media_type == "anime")
            {
                exclusion_media_type = "anime";
            }
            let col_map = commit_collections(
                &svc.db,
                &snap.collections,
                &resolved_mappings,
                &rules,
                &mut report,
            )
            .await?;

            if snap.source_kind.is_sonarr() {
                let total = snap.series.len().max(1);
                for (idx, chunk) in snap.series.chunks(SERIES_CHUNK_SIZE).enumerate() {
                    if ctx.cancel.is_cancelled() {
                        bail!("Arr migration cancelled during series import");
                    }
                    let done = (idx * SERIES_CHUNK_SIZE).min(total);
                    let pct = (55 + ((done as f64 / total as f64) * 25.0) as i32).min(80);
                    let _ = ctx
                        .report_progress(
                            pct,
                            100,
                            Some(format!("Importing series chunk ({done}/{total})...")),
                        )
                        .await;
                    let res = commit_series_chunk(
                        &svc.db,
                        chunk,
                        &snap.series_episodes,
                        &snap.series_episode_files,
                        &resolved_mappings,
                        &rules,
                        &profiles_map,
                        ruleset.as_ref(),
                        payload.cutover_mode,
                        &mut report,
                    )
                    .await?;
                    media_id_map.extend(res.media_id_map);
                    target_id_map.extend(res.target_id_map);
                    ep_id_map.extend(res.ep_id_map);
                    need_refresh_ids.extend(res.need_refresh_ids);
                }
            } else {
                let total = snap.movies.len().max(1);
                for (idx, chunk) in snap.movies.chunks(MOVIES_CHUNK_SIZE).enumerate() {
                    if ctx.cancel.is_cancelled() {
                        bail!("Arr migration cancelled during movie import");
                    }
                    let done = (idx * MOVIES_CHUNK_SIZE).min(total);
                    let pct = (55 + ((done as f64 / total as f64) * 25.0) as i32).min(80);
                    let _ = ctx
                        .report_progress(
                            pct,
                            100,
                            Some(format!("Importing movies chunk ({done}/{total})...")),
                        )
                        .await;
                    let res = commit_movies_chunk(
                        &svc.db,
                        chunk,
                        &resolved_mappings,
                        &rules,
                        &col_map,
                        &profiles_map,
                        ruleset.as_ref(),
                        payload.cutover_mode,
                        &mut report,
                    )
                    .await?;
                    media_id_map.extend(res.media_id_map);
                    target_id_map.extend(res.target_id_map);
                    need_refresh_ids.extend(res.need_refresh_ids);
                }
            }
        }

        if payload.scope.import_exclusions_and_blocklist {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before guardrails import");
            }
            let _ = ctx
                .report_progress(
                    82,
                    100,
                    Some("Importing exclusions and download blocklist...".to_string()),
                )
                .await;
            commit_exclusions_and_blocklist(
                &svc.db,
                snap.source_kind,
                exclusion_media_type,
                &snap.exclusions,
                &snap.blocklist,
                &media_id_map,
                &ep_id_map,
                &mut report,
            )
            .await?;
        }

        // Phase 2: Infrastructure & windowed activity history
        let mut dc_map: HashMap<i64, i64> = HashMap::new();
        if payload.scope.import_download_clients {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before download client import");
            }
            let _ = ctx
                .report_progress(86, 100, Some("Importing download clients...".to_string()))
                .await;
            dc_map = commit_download_clients(
                &svc.db,
                &svc.secret_key,
                &snap,
                &rules.tag_map,
                payload.conflict_policy,
                &mut report,
            )
            .await?;
        }

        if payload.scope.import_indexers {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before indexer import");
            }
            let _ = ctx
                .report_progress(89, 100, Some("Importing indexers...".to_string()))
                .await;
            let idx_map = commit_indexers(
                &svc.db,
                &svc.secret_key,
                &snap,
                &dc_map,
                &rules.tag_map,
                payload.conflict_policy,
                &mut report,
            )
            .await?;
            if !rules.release_profile_indexer_links.is_empty() {
                link_release_profile_indexers(
                    &svc.db,
                    &rules.release_profile_indexer_links,
                    &idx_map,
                    &mut report,
                )
                .await?;
            }
        }

        if payload.scope.import_media_servers || payload.scope.import_notifications {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before connections import");
            }
            let _ = ctx
                .report_progress(
                    92,
                    100,
                    Some("Importing media servers and notifications...".to_string()),
                )
                .await;
            commit_media_servers_and_notifications(
                &svc.db,
                &svc.secret_key,
                &snap,
                &rules.tag_map,
                payload.conflict_policy,
                &payload.scope,
                &mut report,
            )
            .await?;
        }

        if payload.scope.import_import_lists {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before import lists migration");
            }
            let _ = ctx
                .report_progress(94, 100, Some("Importing import lists...".to_string()))
                .await;
            commit_import_lists(
                svc.import_list_hook.as_deref(),
                &snap,
                &resolved_mappings,
                &rules,
                payload.conflict_policy,
                &mut report,
            )
            .await?;
        }

        if payload.scope.history_window != ArrHistoryWindow::None {
            if ctx.cancel.is_cancelled() {
                bail!("Arr migration cancelled before history import");
            }
            let _ = ctx
                .report_progress(96, 100, Some("Importing activity history...".to_string()))
                .await;
            commit_history_chunked(
                &svc.db,
                snap.source_kind,
                &snap.phase2.history,
                &media_id_map,
                &target_id_map,
                &ep_id_map,
                &ctx.cancel,
                &mut report,
            )
            .await?;
        }

        if payload.scope.enqueue_metadata_refresh && !need_refresh_ids.is_empty() {
            let _ = ctx
                .report_progress(
                    98,
                    100,
                    Some("Scheduling background metadata refresh...".to_string()),
                )
                .await;
            let limit = need_refresh_ids.len().clamp(1, 5000);
            let _ = svc
                .jobs
                .enqueue(EnqueueJobRequest {
                    kind: JOB_METADATA_REFRESH.to_string(),
                    queue_class: QueueClass::ExternalApi,
                    dedup_key: Some("metadata_refresh".to_string()),
                    priority: 0,
                    payload: json!({ "limit": limit }),
                    max_attempts: 2,
                    created_by_user_id: None,
                })
                .await;
            report.metadata_refresh_jobs_enqueued = 1;
        }

        let _ = ctx
            .report_progress(100, 100, Some("Migration completed".to_string()))
            .await;
        Ok(Some(serde_json::to_value(report)?))
    }
}
