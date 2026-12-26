//! Background artwork sync job (`artwork_sync`) and reactive single-flight worker loop.
//!
//! Owns `JOB_ARTWORK_SYNC`, `ArtworkSyncJobHandler` (backfill, missing-file verification, retry
//! sweep, soft cap enforcement), and `ArtworkService::spawn_worker` (reactive pending drain +
//! on-demand cache-miss prefetch coalescing).
//! Does *not* own HTTP routes (`marquee-server`) or disk path layout (`artwork::storage`).
//! Invariants: honors `CancellationToken` shutdown cleanly, bounds concurrency to 4, and never
//! lets HTTP `GET` handlers write to the DB.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::entities::media_artwork;
use marquee_domain::{ArtworkKind, ArtworkVariant};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};
use crate::runtime::AppRuntime;

use super::storage::variant_exists;
use super::sync::resolve_variant_rel_path;
use super::{ArtworkOwnerKey, ArtworkService, PrefetchRequest};

pub const JOB_ARTWORK_SYNC: &str = "artwork_sync";
const ARTWORK_SYNC_CONCURRENCY: usize = 4;
const ARTWORK_BATCH_LIMIT: u64 = 500;

/// Scheduled & on-demand job handler for `JOB_ARTWORK_SYNC`.
pub struct ArtworkSyncJobHandler;

#[async_trait]
impl JobHandler for ArtworkSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let meta = ctx.runtime.settings.get_metadata().await?;
        if !meta.settings.artwork_cache_enabled {
            return Ok(Some(json!({
                "enabled": false,
                "message": "Artwork cache disabled",
            })));
        }

        let backfilled = ctx
            .runtime
            .artwork
            .backfill_missing_rows(meta.settings.artwork_cache_season_posters)
            .await?;
        if ctx.cancel.is_cancelled() {
            return Ok(None);
        }

        let restored_pending = ctx.runtime.artwork.requeue_missing_files().await?;
        let (cached_ok, failed) = ctx
            .runtime
            .artwork
            .drain_due_rows(&ctx.cancel, meta.settings.artwork_cache_season_posters, true)
            .await?;
        let evicted = ctx
            .runtime
            .artwork
            .enforce_soft_max_mb(meta.settings.artwork_cache_max_mb)
            .await?;
        let sidecar_summary = if !ctx.cancel.is_cancelled() {
            ctx.runtime
                .artwork
                .export_all_cached_sidecars(&ctx.cancel)
                .await?
        } else {
            super::SidecarExportSummary::default()
        };
        let sidecar_suffix = if sidecar_summary.written > 0 {
            format!(", {} sidecars exported", sidecar_summary.written)
        } else {
            String::new()
        };

        Ok(Some(json!({
            "enabled": true,
            "backfilled": backfilled,
            "requeued_missing": restored_pending,
            "cached": cached_ok,
            "failed": failed,
            "evicted": evicted,
            "sidecars_written": sidecar_summary.written,
            "sidecars_skipped": sidecar_summary.skipped,
            "sidecars_failed": sidecar_summary.failed,
            "message": format!(
                "Artwork sync complete: {cached_ok} cached, {failed} failed, {backfilled} backfilled, {restored_pending} re-queued{sidecar_suffix}"
            ),
        })))
    }
}

impl ArtworkService {
    /// Scans `cached` rows and resets any whose canonical `Full` file vanished from disk back to
    /// `pending` (e.g., after a database restore onto an empty `media_cover/` folder).
    pub(super) async fn requeue_missing_files(&self) -> Result<u64, CoreError> {
        let conn = self.inner.db.read().conn();
        let cached_rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::State.eq("cached"))
            .all(conn)
            .await?;

        let mut missing_ids = Vec::new();
        for row in cached_rows {
            let Ok(kind) = row.kind.parse::<ArtworkKind>() else {
                continue;
            };
            let Some(rel) = resolve_variant_rel_path(conn, &row, kind, ArtworkVariant::Full).await?
            else {
                continue;
            };
            if !variant_exists(&self.inner.media_cover_dir, &rel) {
                missing_ids.push(row.id);
            }
        }
        if missing_ids.is_empty() {
            return Ok(0);
        }
        let count = missing_ids.len() as u64;
        let now = Utc::now().fixed_offset();
        for chunk in missing_ids.chunks(500) {
            let ids = chunk.to_vec();
            self.inner
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        media_artwork::Entity::update_many()
                            .col_expr(
                                media_artwork::Column::State,
                                sea_orm::sea_query::Expr::value("pending"),
                            )
                            .col_expr(
                                media_artwork::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(media_artwork::Column::Id.is_in(ids))
                            .exec(tx)
                            .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }
        Ok(count)
    }

    /// Drains `pending` rows (and optionally due `failed` rows) with bounded concurrency.
    pub(super) async fn drain_due_rows(
        &self,
        cancel: &CancellationToken,
        include_seasons: bool,
        include_due_failed: bool,
    ) -> Result<(u64, u64), CoreError> {
        let mut cached_ok = 0u64;
        let mut failed = 0u64;

        while !cancel.is_cancelled() {
            let now = Utc::now().fixed_offset();
            let mut cond = Condition::any().add(media_artwork::Column::State.eq("pending"));
            if include_due_failed {
                cond = cond.add(
                    Condition::all()
                        .add(media_artwork::Column::State.eq("failed"))
                        .add(
                            Condition::any()
                                .add(media_artwork::Column::NextRetryAt.is_null())
                                .add(media_artwork::Column::NextRetryAt.lte(now)),
                        ),
                );
            }
            let mut q = media_artwork::Entity::find()
                .filter(cond)
                .filter(media_artwork::Column::Kind.is_in([
                    ArtworkKind::Poster.as_str(),
                    ArtworkKind::Fanart.as_str(),
                    ArtworkKind::Banner.as_str(),
                    ArtworkKind::Clearlogo.as_str(),
                ]));
            if !include_seasons {
                q = q.filter(media_artwork::Column::SeasonId.is_null());
            }
            let batch = q
                .order_by_asc(media_artwork::Column::UpdatedAt)
                .order_by_asc(media_artwork::Column::Id)
                .limit(ARTWORK_BATCH_LIMIT)
                .all(self.inner.db.read().conn())
                .await?;

            if batch.is_empty() {
                break;
            }
            let batch_len = batch.len();
            let service = self.clone();
            let results: Vec<bool> = stream::iter(batch)
                .map(|row| {
                    let svc = service.clone();
                    let cancel = cancel.clone();
                    async move {
                        if cancel.is_cancelled() {
                            return false;
                        }
                        match svc.process_artwork_row(row).await {
                            Ok(ok) => ok,
                            Err(err) => {
                                tracing::warn!(error = %err, "artwork processing failed");
                                false
                            }
                        }
                    }
                })
                .buffer_unordered(ARTWORK_SYNC_CONCURRENCY)
                .collect()
                .await;

            for ok in results {
                if ok {
                    cached_ok += 1;
                } else {
                    failed += 1;
                }
            }
            if (batch_len as u64) < ARTWORK_BATCH_LIMIT || !include_due_failed {
                break;
            }
        }
        Ok((cached_ok, failed))
    }

    async fn handle_prefetch_request(&self, req: PrefetchRequest) {
        let result = self.execute_prefetch(&req.owner, req.kind, &req.source_url).await;
        let msg = result.map_err(|e| e.to_string());
        let tx = {
            let mut map = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.remove(&req.key)
        };
        if let Some(tx) = tx {
            let _ = tx.send(msg);
        }
    }

    async fn execute_prefetch(
        &self,
        owner: &ArtworkOwnerKey,
        kind: ArtworkKind,
        source_url: &str,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let owner_val = *owner;
        let url_owned = source_url.to_string();

        // Ensure a media_artwork row exists for ONLY the requested slot (never touch sibling slots).
        let row = self
            .inner
            .db
            .write_tx_retry(|tx| {
                let url_owned = url_owned.clone();
                Box::pin(async move {
                    let _ = super::sync::sync_single_artwork_slot_in_tx(
                        tx,
                        owner_val,
                        kind,
                        url_owned.as_str(),
                        now,
                    )
                    .await?;
                    match owner_val {
                        ArtworkOwnerKey::Media(mid) => media_artwork::Entity::find()
                            .filter(media_artwork::Column::MediaItemId.eq(mid))
                            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                            .one(tx)
                            .await
                            .map_err(CoreError::from),
                        ArtworkOwnerKey::Season { season_id, .. } => media_artwork::Entity::find()
                            .filter(media_artwork::Column::SeasonId.eq(season_id))
                            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                            .one(tx)
                            .await
                            .map_err(CoreError::from),
                        ArtworkOwnerKey::Collection(cid) => media_artwork::Entity::find()
                            .filter(media_artwork::Column::CollectionId.eq(cid))
                            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                            .one(tx)
                            .await
                            .map_err(CoreError::from),
                    }
                })
            })
            .await?;

        let Some(row) = row else {
            return Err(CoreError::NotFound("Artwork row missing".to_string()));
        };
        let ok = self.process_artwork_row(row).await?;
        if ok {
            Ok(())
        } else {
            Err(CoreError::External("Artwork fetch failed".to_string()))
        }
    }

    /// Spawns the instance-owned reactive artwork workers on `runtime.tasks`.
    /// Runs on-demand HTTP `GET` cache-miss prefetches and reactive `pending_notify` background
    /// drains on separate tasks so interactive misses never block behind a large sync sweep.
    pub fn spawn_worker(runtime: Arc<AppRuntime>) {
        let mut rx_opt = runtime
            .artwork
            .inner
            .prefetch_rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(mut prefetch_rx) = rx_opt.take() else {
            return;
        };
        runtime
            .artwork
            .inner
            .worker_started
            .store(true, std::sync::atomic::Ordering::Release);

        let prefetch_svc = runtime.artwork.clone();
        let prefetch_cancel = runtime.shutdown.clone();
        runtime.tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = prefetch_cancel.cancelled() => break,
                    maybe_req = prefetch_rx.recv() => {
                        match maybe_req {
                            Some(req) => prefetch_svc.handle_prefetch_request(req).await,
                            None => break,
                        }
                    }
                }
            }
        });

        let drain_svc = runtime.artwork.clone();
        let settings = runtime.settings.clone();
        let drain_cancel = runtime.shutdown.clone();
        runtime.tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = drain_cancel.cancelled() => break,
                    _ = drain_svc.inner.pending_notify.notified() => {
                        if drain_cancel.is_cancelled() {
                            break;
                        }
                        let meta = match settings.get_metadata().await {
                            Ok(m) => m.settings,
                            Err(_) => continue,
                        };
                        if !meta.artwork_cache_enabled {
                            continue;
                        }
                        let _ = drain_svc
                            .drain_due_rows(&drain_cancel, meta.artwork_cache_season_posters, false)
                            .await;
                    }
                }
            }
        });
    }
}
