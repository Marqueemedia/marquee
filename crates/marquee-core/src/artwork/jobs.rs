//! Background artwork sync job (`artwork_sync`) and reactive bounded-concurrency worker loops.
//!
//! Owns `JOB_ARTWORK_SYNC`, `ArtworkSyncJobHandler` (backfill, missing-file verification, retry
//! sweep, soft cap enforcement), and `ArtworkService::spawn_worker` (reactive pending drain +
//! bounded-concurrency on-demand cache-miss prefetch coalescing).
//! Does *not* own HTTP routes (`marquee-server`) or disk path layout (`artwork::storage`).
//! Invariants: honors `CancellationToken` shutdown cleanly, keyset-paginates `drain_due_rows` and
//! `requeue_missing_files` (never looping infinitely on storage errors), never re-downloads
//! `'evicted'` rows during bulk sync, and respects `failed` retry backoff on prefetch.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::PgLockExt;
use marquee_db::entities::media_artwork;
use marquee_domain::{ArtworkKind, ArtworkVariant};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::jobs::{JobContext, JobHandler};
use crate::runtime::AppRuntime;

use super::storage::variant_exists;
use super::sync::{
    ProcessRowOutcome, batch_load_seasons, resolve_owner_rel_dir,
    resolve_variant_rel_path_from_map,
};
use super::{ArtworkOwnerKey, ArtworkService, PrefetchRequest};

pub const JOB_ARTWORK_SYNC: &str = "artwork_sync";
const ARTWORK_SYNC_CONCURRENCY: usize = 4;
const PREFETCH_CONCURRENCY: usize = 4;
const ARTWORK_BATCH_LIMIT: u64 = 500;
const MAX_REACTIVE_DRAIN_BATCHES: usize = 40;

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
            .backfill_missing_rows(meta.settings.artwork_cache_season_posters, &ctx.cancel)
            .await?;
        if ctx.cancel.is_cancelled() {
            return Ok(None);
        }

        let restored_pending = ctx
            .runtime
            .artwork
            .requeue_missing_files(&ctx.cancel)
            .await?;
        let (cached_ok, failed) = ctx
            .runtime
            .artwork
            .drain_due_rows(&ctx.cancel, meta.settings.artwork_cache_season_posters, true)
            .await?;
        let evicted = ctx
            .runtime
            .artwork
            .enforce_soft_max_mb(meta.settings.artwork_cache_max_mb, &ctx.cancel)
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
    /// Keyset-paginated scan of `cached` rows that resets any whose canonical `Full` file vanished
    /// from disk back to `pending` (e.g., after a DB restore onto an empty `media_cover/` folder).
    pub(super) async fn requeue_missing_files(
        &self,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        let conn = self.inner.db.read().conn();
        let mut last_id = 0i64;
        let mut missing_ids = Vec::new();

        while !cancel.is_cancelled() {
            let batch = media_artwork::Entity::find()
                .filter(media_artwork::Column::State.eq("cached"))
                .filter(media_artwork::Column::Id.gt(last_id))
                .order_by_asc(media_artwork::Column::Id)
                .limit(ARTWORK_BATCH_LIMIT)
                .all(conn)
                .await?;
            if batch.is_empty() {
                break;
            }
            last_id = batch.last().map(|r| r.id).unwrap_or(last_id);

            let season_ids: Vec<i64> = batch.iter().filter_map(|r| r.season_id).collect();
            let season_map = batch_load_seasons(conn, &season_ids).await?;
            let mut checks = Vec::with_capacity(batch.len());
            for row in batch {
                let Ok(kind) = row.kind.parse::<ArtworkKind>() else {
                    continue;
                };
                let rels: Vec<_> = ArtworkVariant::variants_for_kind(kind)
                    .iter()
                    .filter_map(|&variant| {
                        resolve_variant_rel_path_from_map(&row, kind, variant, &season_map)
                    })
                    .collect();
                if !rels.is_empty() {
                    checks.push((row.id, rels));
                }
            }
            let root = self.inner.media_cover_dir.clone();
            let cancel_fs = cancel.clone();
            let batch_missing = tokio::task::spawn_blocking(move || {
                let mut miss = Vec::new();
                for (id, rels) in checks {
                    if cancel_fs.is_cancelled() {
                        break;
                    }
                    if rels.iter().any(|rel| !variant_exists(&root, rel)) {
                        miss.push(id);
                    }
                }
                miss
            })
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork verify panicked: {e}")))?;
            missing_ids.extend(batch_missing);
        }

        if missing_ids.is_empty() || cancel.is_cancelled() {
            return Ok(0);
        }
        let now = Utc::now().fixed_offset();
        let mut requeued = 0u64;
        for chunk in missing_ids.chunks(500) {
            if cancel.is_cancelled() {
                break;
            }
            let mut ids = chunk.to_vec();
            ids.sort_unstable();
            requeued += self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        let locked_ids: Vec<i64> = media_artwork::Entity::find()
                            .select_only()
                            .column(media_artwork::Column::Id)
                            .filter(media_artwork::Column::Id.is_in(ids))
                            .filter(media_artwork::Column::State.eq("cached"))
                            .order_by_asc(media_artwork::Column::Id)
                            .lock_exclusive_pg(tx)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if locked_ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let updated = locked_ids.len() as u64;
                        media_artwork::Entity::update_many()
                            .col_expr(
                                media_artwork::Column::State,
                                sea_orm::sea_query::Expr::value("pending"),
                            )
                            .col_expr(
                                media_artwork::Column::ContentHash,
                                sea_orm::sea_query::Expr::value(Option::<String>::None),
                            )
                            .col_expr(
                                media_artwork::Column::Format,
                                sea_orm::sea_query::Expr::value(Option::<String>::None),
                            )
                            .col_expr(
                                media_artwork::Column::Width,
                                sea_orm::sea_query::Expr::value(Option::<i32>::None),
                            )
                            .col_expr(
                                media_artwork::Column::Height,
                                sea_orm::sea_query::Expr::value(Option::<i32>::None),
                            )
                            .col_expr(
                                media_artwork::Column::ByteSize,
                                sea_orm::sea_query::Expr::value(0i64),
                            )
                            .col_expr(
                                media_artwork::Column::VariantsMask,
                                sea_orm::sea_query::Expr::value(0i32),
                            )
                            .col_expr(
                                media_artwork::Column::CachedAt,
                                sea_orm::sea_query::Expr::value(
                                    Option::<chrono::DateTime<chrono::FixedOffset>>::None,
                                ),
                            )
                            .col_expr(
                                media_artwork::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(media_artwork::Column::Id.is_in(locked_ids))
                            .exec(tx)
                            .await?;
                        Ok(updated)
                    })
                })
                .await?;
        }
        Ok(requeued)
    }

    /// Keyset-paginated drain of `pending` rows (and optionally due `failed` rows, never
    /// `'evicted'`) with bounded concurrency. Aborts immediately on local storage write errors so
    /// a full/read-only disk cannot spin downloading upstream CDNs forever.
    pub(super) async fn drain_due_rows(
        &self,
        cancel: &CancellationToken,
        include_seasons: bool,
        include_due_failed: bool,
    ) -> Result<(u64, u64), CoreError> {
        let mut cached_ok = 0u64;
        let mut failed = 0u64;
        let mut last_id = 0i64;
        let mut batches = 0usize;

        while !cancel.is_cancelled() {
            if !include_due_failed && batches >= MAX_REACTIVE_DRAIN_BATCHES {
                break;
            }
            batches += 1;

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
                .filter(media_artwork::Column::Id.gt(last_id))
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
                .order_by_asc(media_artwork::Column::Id)
                .limit(ARTWORK_BATCH_LIMIT)
                .all(self.inner.db.read().conn())
                .await?;

            if batch.is_empty() {
                break;
            }
            last_id = batch.last().map(|r| r.id).unwrap_or(last_id);
            let batch_len = batch.len();
            let service = self.clone();
            let results: Vec<ProcessRowOutcome> = stream::iter(batch)
                .map(|row| {
                    let svc = service.clone();
                    let cancel = cancel.clone();
                    async move {
                        if cancel.is_cancelled() {
                            return ProcessRowOutcome::Cancelled;
                        }
                        match svc.process_artwork_row(row, &cancel, true).await {
                            Ok(outcome) => outcome,
                            Err(err) => {
                                let safe = redact_secrets_in_text(&err.to_string());
                                tracing::warn!(error = %safe, "artwork processing failed");
                                ProcessRowOutcome::Failed
                            }
                        }
                    }
                })
                .buffer_unordered(ARTWORK_SYNC_CONCURRENCY)
                .collect()
                .await;

            let mut saw_storage_error = false;
            for outcome in results {
                match outcome {
                    ProcessRowOutcome::Cached => cached_ok += 1,
                    ProcessRowOutcome::Failed => failed += 1,
                    ProcessRowOutcome::StorageError => {
                        failed += 1;
                        saw_storage_error = true;
                    }
                    ProcessRowOutcome::Skipped
                    | ProcessRowOutcome::AlreadyActive
                    | ProcessRowOutcome::Cancelled => {}
                }
            }
            if saw_storage_error {
                tracing::warn!("aborting artwork drain sweep due to local storage write error");
                break;
            }
            if (batch_len as u64) < ARTWORK_BATCH_LIMIT {
                break;
            }
        }
        Ok((cached_ok, failed))
    }

    async fn handle_prefetch_request(&self, mut req: PrefetchRequest, cancel: &CancellationToken) {
        let (result, cached_row) = self
            .execute_prefetch(&req.owner, req.kind, &req.source_url, cancel)
            .await;
        // Wake waiting HTTP GET handlers BEFORE best-effort sidecar export so slow NAS mounts
        // never push on-demand artwork serves past PREFETCH_WAIT_TIMEOUT.
        req.guard.finish(result.map_err(|e| e.to_string()));
        if let Some(row) = cached_row {
            self.export_sidecars_for_cached_row(&row, req.kind).await;
        }
    }

    async fn find_owner_artwork_row<C: sea_orm::ConnectionTrait>(
        conn: &C,
        owner: ArtworkOwnerKey,
        kind: ArtworkKind,
    ) -> Result<Option<media_artwork::Model>, CoreError> {
        match owner {
            ArtworkOwnerKey::Media(mid) => media_artwork::Entity::find()
                .filter(media_artwork::Column::MediaItemId.eq(mid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(conn)
                .await
                .map_err(CoreError::from),
            ArtworkOwnerKey::Season { season_id, .. } => media_artwork::Entity::find()
                .filter(media_artwork::Column::SeasonId.eq(season_id))
                .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                .one(conn)
                .await
                .map_err(CoreError::from),
            ArtworkOwnerKey::Collection(cid) => media_artwork::Entity::find()
                .filter(media_artwork::Column::CollectionId.eq(cid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(conn)
                .await
                .map_err(CoreError::from),
        }
    }

    async fn execute_prefetch(
        &self,
        owner: &ArtworkOwnerKey,
        kind: ArtworkKind,
        source_url: &str,
        cancel: &CancellationToken,
    ) -> (Result<(), CoreError>, Option<media_artwork::Model>) {
        let owner_val = *owner;
        let requested_hash = super::slots::sha256_hex(source_url.trim());
        let existing_read = match Self::find_owner_artwork_row(
            self.inner.db.read().conn(),
            owner_val,
            kind,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return (Err(e), None),
        };

        let row = if let Some(r) = existing_read
            && r.source_url_hash == requested_hash
        {
            Some(r)
        } else {
            let now = Utc::now().fixed_offset();
            let url_owned = source_url.to_string();
            match self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let url_owned = url_owned.clone();
                    Box::pin(async move {
                        let _ = super::slots::sync_single_artwork_slot_in_tx(
                            tx,
                            owner_val,
                            kind,
                            url_owned.as_str(),
                            now,
                        )
                        .await?;
                        Self::find_owner_artwork_row(tx, owner_val, kind).await
                    })
                })
                .await
            {
                Ok(r) => r,
                Err(e) => return (Err(e), None),
            }
        };

        let Some(row) = row else {
            return (
                Err(CoreError::NotFound("Artwork row missing".to_string())),
                None,
            );
        };
        if row.state == "failed"
            && row
                .next_retry_at
                .is_some_and(|next| next.with_timezone(&Utc) > Utc::now())
        {
            return (
                Err(CoreError::External(
                    "Artwork is in retry backoff".to_string(),
                )),
                None,
            );
        }
        let owner_rel_dir = match resolve_owner_rel_dir(self.inner.db.read().conn(), &row).await {
            Ok(Some(d)) => d,
            Ok(None) => {
                return (
                    Err(CoreError::NotFound("Artwork owner missing".to_string())),
                    None,
                );
            }
            Err(e) => return (Err(e), None),
        };
        if row.state == "cached" {
            let root = self.inner.media_cover_dir.clone();
            let rels: Vec<_> = ArtworkVariant::variants_for_kind(kind)
                .iter()
                .map(|&v| owner_rel_dir.join(ArtworkVariant::disk_filename(kind, v)))
                .collect();
            let all_present = tokio::task::spawn_blocking(move || {
                rels.iter().all(|rel| variant_exists(&root, rel))
            })
            .await
            .unwrap_or(false);
            if all_present {
                return (Ok(()), None);
            }
            // Fall through to self-heal missing variant file(s) on disk.
        }
        let row_id = row.id;
        let row_for_sidecar = row.clone();
        let slot_key = (owner_rel_dir, kind);
        match self.process_artwork_row(row, cancel, false).await {
            Ok(ProcessRowOutcome::Cached) => (Ok(()), Some(row_for_sidecar)),
            Ok(ProcessRowOutcome::AlreadyActive) => {
                // Another worker (e.g. background drain) is currently downloading this slot.
                let deadline = tokio::time::Instant::now() + super::PREFETCH_WAIT_TIMEOUT;
                while tokio::time::Instant::now() < deadline {
                    if cancel.is_cancelled() {
                        return (Err(CoreError::External("Artwork cancelled".into())), None);
                    }
                    let still_active = self
                        .inner
                        .active_slots
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&slot_key);
                    if !still_active {
                        break;
                    }
                    tokio::select! {
                        () = cancel.cancelled() => {
                            return (Err(CoreError::External("Artwork cancelled".into())), None);
                        }
                        () = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
                    }
                }
                let state = media_artwork::Entity::find_by_id(row_id)
                    .select_only()
                    .column(media_artwork::Column::State)
                    .into_tuple::<String>()
                    .one(self.inner.db.read().conn())
                    .await;
                if matches!(state, Ok(Some(ref s)) if s == "cached") {
                    (Ok(()), None)
                } else {
                    (Err(CoreError::External("Artwork fetch failed".to_string())), None)
                }
            }
            Ok(ProcessRowOutcome::Cancelled) => {
                (Err(CoreError::External("Artwork cancelled".into())), None)
            }
            Ok(_) => (Err(CoreError::External("Artwork fetch failed".to_string())), None),
            Err(e) => (Err(e), None),
        }
    }

    /// Spawns the instance-owned reactive artwork workers on `runtime.tasks`.
    /// Runs on-demand HTTP `GET` cache-miss prefetches with bounded concurrency so a single slow
    /// upstream never head-of-line blocks unrelated misses.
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
        *runtime
            .artwork
            .inner
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = runtime.shutdown.clone();

        let prefetch_svc = runtime.artwork.clone();
        let prefetch_cancel = runtime.shutdown.clone();
        let prefetch_tasks = runtime.tasks.clone();
        let prefetch_sem = Arc::new(Semaphore::new(PREFETCH_CONCURRENCY));
        runtime.tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = prefetch_cancel.cancelled() => break,
                    maybe_req = prefetch_rx.recv() => {
                        let Some(req) = maybe_req else { break };
                        let permit = tokio::select! {
                            _ = prefetch_cancel.cancelled() => break,
                            p = prefetch_sem.clone().acquire_owned() => match p {
                                Ok(p) => p,
                                Err(_) => break,
                            }
                        };
                        let svc = prefetch_svc.clone();
                        let cancel = prefetch_cancel.clone();
                        prefetch_tasks.spawn(async move {
                            let _permit = permit;
                            svc.handle_prefetch_request(req, &cancel).await;
                        });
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
                        if let Ok((cached_ok, _)) = drain_svc
                            .drain_due_rows(&drain_cancel, meta.artwork_cache_season_posters, false)
                            .await
                            && cached_ok > 0
                            && meta.artwork_cache_max_mb > 0
                            && !drain_cancel.is_cancelled()
                        {
                            let _ = drain_svc
                                .enforce_soft_max_mb(meta.artwork_cache_max_mb, &drain_cancel)
                                .await;
                        }
                    }
                }
            }
        });
    }
}
