//! Artwork fetch/decode/persist execution and soft-cap eviction (`enforce_soft_max_mb`).
//!
//! Owns `process_artwork_row`, `ProcessRowOutcome`, `enforce_soft_max_mb`, `resolve_owner_rel_dir`,
//! and `resolve_variant_rel_path`. Does *not* own in-TX slot upserts (`artwork::slots`), read-only
//! revision loaders (`artwork::revisions`), or job scheduling (`artwork::jobs`).
//! Invariants: never holds DB write TXs across HTTP/decode/FS; guards per-row work with
//! `active_row_ids`; checks `cache_epoch` and locks row (`lock_exclusive_pg`) before committing;
//! transitions evicted rows to `'evicted'` (never `'pending'`) to prevent re-download thrashing.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Duration, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{media_artwork, seasons};
use marquee_domain::{ArtworkKind, ArtworkVariant};
use marquee_integrations::{
    ArtworkFetchError, ArtworkFetchPolicy, fetch_and_process_artwork_with_policy,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

use super::storage::{
    collection_variant_rel, media_variant_rel, owner_rel_dir_for_collection,
    owner_rel_dir_for_media, owner_rel_dir_for_season, remove_kind_variants, season_variant_rel,
    write_variants_atomic,
};
use super::ArtworkService;

const SQL_IN_CHUNK_SIZE: usize = 500;
const RETRY_BACKOFF_SECS: &[i64] = &[900, 3_600, 21_600, 86_400, 604_800];
const PERMANENT_BACKOFF_SECS: i64 = 604_800;

/// Outcome from [`ArtworkService::process_artwork_row`] so callers accurately tally
/// successes, failures, concurrent ownership, cancellations, and fatal local storage errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessRowOutcome {
    Cached,
    Failed,
    Skipped,
    AlreadyActive,
    Cancelled,
    StorageError,
}

fn retry_delay_secs(failure_count: i32, permanent: bool) -> i64 {
    if permanent {
        return PERMANENT_BACKOFF_SECS;
    }
    let idx = (failure_count.saturating_sub(1) as usize).min(RETRY_BACKOFF_SECS.len() - 1);
    RETRY_BACKOFF_SECS[idx]
}

pub(super) async fn batch_load_seasons(
    conn: &DatabaseConnection,
    season_ids: &[i64],
) -> Result<HashMap<i64, (i64, i32)>, CoreError> {
    let mut out = HashMap::new();
    if season_ids.is_empty() {
        return Ok(out);
    }
    let mut sorted = season_ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for chunk in sorted.chunks(SQL_IN_CHUNK_SIZE) {
        let rows: Vec<(i64, i64, i32)> = seasons::Entity::find()
            .select_only()
            .column(seasons::Column::Id)
            .column(seasons::Column::MediaItemId)
            .column(seasons::Column::SeasonNumber)
            .filter(seasons::Column::Id.is_in(chunk.to_vec()))
            .into_tuple()
            .all(conn)
            .await?;
        for (id, mid, sn) in rows {
            out.insert(id, (mid, sn));
        }
    }
    Ok(out)
}

pub(super) async fn resolve_owner_rel_dir(
    conn: &DatabaseConnection,
    row: &media_artwork::Model,
) -> Result<Option<PathBuf>, CoreError> {
    if let Some(mid) = row.media_item_id {
        return Ok(Some(owner_rel_dir_for_media(mid)));
    }
    if let Some(sid) = row.season_id {
        let season = seasons::Entity::find_by_id(sid).one(conn).await?;
        return Ok(season.map(|s| owner_rel_dir_for_season(s.media_item_id, s.season_number)));
    }
    if let Some(cid) = row.collection_id {
        return Ok(Some(owner_rel_dir_for_collection(cid)));
    }
    Ok(None)
}

pub(super) fn resolve_variant_rel_path_from_map(
    row: &media_artwork::Model,
    kind: ArtworkKind,
    variant: ArtworkVariant,
    season_map: &HashMap<i64, (i64, i32)>,
) -> Option<PathBuf> {
    if let Some(mid) = row.media_item_id {
        return Some(media_variant_rel(mid, kind, variant));
    }
    if let Some(sid) = row.season_id {
        let &(mid, sn) = season_map.get(&sid)?;
        return Some(season_variant_rel(mid, sn, variant));
    }
    if let Some(cid) = row.collection_id {
        return Some(collection_variant_rel(cid, kind, variant));
    }
    None
}

struct ActiveRowGuard {
    service: ArtworkService,
    row_id: i64,
}

impl Drop for ActiveRowGuard {
    fn drop(&mut self) {
        self.service
            .inner
            .active_row_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.row_id);
    }
}

impl ArtworkService {
    /// Downloads, validates, encodes, atomically stores, and records the result for one
    /// `media_artwork` row. Never holds a DB write transaction open across HTTP or decoding.
    pub(super) async fn process_artwork_row(
        &self,
        row: media_artwork::Model,
        cancel: &CancellationToken,
    ) -> Result<ProcessRowOutcome, CoreError> {
        if cancel.is_cancelled() {
            return Ok(ProcessRowOutcome::Cancelled);
        }
        let Ok(kind) = row.kind.parse::<ArtworkKind>() else {
            return Ok(ProcessRowOutcome::Skipped);
        };
        let acquired = self
            .inner
            .active_row_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(row.id);
        if !acquired {
            return Ok(ProcessRowOutcome::AlreadyActive);
        }
        let _guard = ActiveRowGuard {
            service: self.clone(),
            row_id: row.id,
        };

        let Some(owner_rel_dir) = resolve_owner_rel_dir(self.inner.db.read().conn(), &row).await?
        else {
            return Ok(ProcessRowOutcome::Skipped);
        };

        let epoch_at_start = self.inner.cache_epoch.load(Ordering::Acquire);
        let policy = if self.inner.allow_local_fetch_for_tests.load(Ordering::Acquire) {
            ArtworkFetchPolicy::AllowLoopbackForTests
        } else {
            ArtworkFetchPolicy::PublicOnly
        };

        let fetch_res = fetch_and_process_artwork_with_policy(
            &self.inner.http_factory,
            &self.inner.http_resilience,
            &self.inner.decode_semaphore,
            &row.source_url,
            kind,
            policy,
            cancel,
        )
        .await;

        let now = Utc::now().fixed_offset();
        match fetch_res {
            Ok(art) => {
                if cancel.is_cancelled() {
                    return Ok(ProcessRowOutcome::Cancelled);
                }
                if self.inner.cache_epoch.load(Ordering::Acquire) != epoch_at_start {
                    return Ok(ProcessRowOutcome::Skipped);
                }
                // Re-verify row still points to the same URL before overwriting files on disk.
                let still_current = media_artwork::Entity::find_by_id(row.id)
                    .select_only()
                    .column(media_artwork::Column::SourceUrlHash)
                    .into_tuple::<String>()
                    .one(self.inner.db.read().conn())
                    .await?;
                if still_current.as_deref() != Some(row.source_url_hash.as_str()) {
                    return Ok(ProcessRowOutcome::Skipped);
                }

                let root = self.inner.media_cover_dir.clone();
                let dir_rel = owner_rel_dir.clone();
                let variants = art.variants;
                let write_res = tokio::task::spawn_blocking(move || {
                    write_variants_atomic(&root, &dir_rel, kind, &variants)
                })
                .await
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork write panicked: {e}")))?;
                if let Err(err) = write_res {
                    tracing::warn!(
                        artwork_id = row.id,
                        error = %marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
                        "local artwork cache write failed"
                    );
                    return Ok(ProcessRowOutcome::StorageError);
                }

                let row_id = row.id;
                let source_hash = row.source_url_hash.clone();
                let content_hash = art.content_hash;
                let format = art.format.as_str().to_string();
                let width = i32::try_from(art.width).ok();
                let height = i32::try_from(art.height).ok();
                let byte_size = i64::try_from(art.total_bytes).unwrap_or(i64::MAX);
                let variants_mask = art.variants_mask;
                let epoch_ref = self.inner.cache_epoch.clone();

                let committed = self
                    .inner
                    .db
                    .write_tx_retry(|tx| {
                        let source_hash = source_hash.clone();
                        let content_hash = content_hash.clone();
                        let format = format.clone();
                        let epoch_ref = epoch_ref.clone();
                        Box::pin(async move {
                            if epoch_ref.load(Ordering::Acquire) != epoch_at_start {
                                return Ok::<bool, CoreError>(false);
                            }
                            let Some(current) = media_artwork::Entity::find_by_id(row_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                            else {
                                return Ok(false);
                            };
                            if current.source_url_hash != source_hash {
                                return Ok(false);
                            }
                            let mut active: media_artwork::ActiveModel = current.into();
                            active.content_hash = Set(Some(content_hash));
                            active.format = Set(Some(format));
                            active.width = Set(width);
                            active.height = Set(height);
                            active.byte_size = Set(byte_size);
                            active.variants_mask = Set(variants_mask);
                            active.state = Set("cached".to_string());
                            active.failure_count = Set(0);
                            active.last_error = Set(None);
                            active.next_retry_at = Set(None);
                            active.cached_at = Set(Some(now));
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                            Ok(true)
                        })
                    })
                    .await?;
                if committed {
                    self.export_sidecars_for_cached_row(&row, kind).await;
                    Ok(ProcessRowOutcome::Cached)
                } else {
                    // Clean up freshly written files when owner vanished or cache was cleared mid-flight.
                    let root = self.inner.media_cover_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        remove_kind_variants(&root, &owner_rel_dir, kind);
                    })
                    .await;
                    Ok(ProcessRowOutcome::Skipped)
                }
            }
            Err(ArtworkFetchError::Cancelled) => Ok(ProcessRowOutcome::Cancelled),
            Err(err) => {
                let permanent = err.is_permanent();
                let redacted = err.redacted_message();
                let row_id = row.id;
                let source_hash = row.source_url_hash.clone();
                self.inner
                    .db
                    .write_tx_retry(|tx| {
                        let source_hash = source_hash.clone();
                        let redacted = redacted.clone();
                        Box::pin(async move {
                            let Some(current) = media_artwork::Entity::find_by_id(row_id)
                                .lock_exclusive_pg(tx)
                                .one(tx)
                                .await?
                            else {
                                return Ok::<(), CoreError>(());
                            };
                            if current.source_url_hash != source_hash {
                                return Ok(());
                            }
                            let next_failures = current.failure_count.saturating_add(1);
                            let delay = retry_delay_secs(next_failures, permanent);
                            let next_retry = (Utc::now() + Duration::seconds(delay)).fixed_offset();
                            let mut active: media_artwork::ActiveModel = current.into();
                            active.state = Set("failed".to_string());
                            active.failure_count = Set(next_failures);
                            active.last_error = Set(Some(redacted));
                            active.next_retry_at = Set(Some(next_retry));
                            active.updated_at = Set(now);
                            active.update(tx).await?;
                            Ok(())
                        })
                    })
                    .await?;
                Ok(ProcessRowOutcome::Failed)
            }
        }
    }

    /// Evicts oldest cached entries when `artwork_cache_max_mb > 0` and total cached bytes exceed
    /// the configured soft cap. Marks evicted rows `'evicted'` so scheduled syncs do not thrash.
    pub(super) async fn enforce_soft_max_mb(
        &self,
        max_mb: u64,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        if max_mb == 0 || cancel.is_cancelled() {
            return Ok(0);
        }
        let max_bytes = max_mb.saturating_mul(1024 * 1024);
        let conn = self.inner.db.read().conn();
        type EvictionCandidateRow = (i64, Option<i64>, Option<i64>, Option<i64>, String, i64);
        let rows: Vec<EvictionCandidateRow> =
            media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::Id)
                .column(media_artwork::Column::MediaItemId)
                .column(media_artwork::Column::SeasonId)
                .column(media_artwork::Column::CollectionId)
                .column(media_artwork::Column::Kind)
                .column(media_artwork::Column::ByteSize)
                .filter(media_artwork::Column::State.eq("cached"))
                .order_by_asc(media_artwork::Column::CachedAt)
                .order_by_asc(media_artwork::Column::Id)
                .into_tuple()
                .all(conn)
                .await?;

        let mut total_bytes: u64 = rows.iter().map(|r| r.5.max(0) as u64).sum();
        if total_bytes <= max_bytes {
            return Ok(0);
        }

        let mut to_evict = Vec::new();
        let mut season_ids = Vec::new();
        for row in rows {
            if total_bytes <= max_bytes {
                break;
            }
            total_bytes = total_bytes.saturating_sub(row.5.max(0) as u64);
            if let Some(sid) = row.2 {
                season_ids.push(sid);
            }
            to_evict.push(row);
        }
        if to_evict.is_empty() || cancel.is_cancelled() {
            return Ok(0);
        }

        let season_map = batch_load_seasons(conn, &season_ids).await?;
        let mut targets = Vec::with_capacity(to_evict.len());
        let mut evicted_ids = Vec::with_capacity(to_evict.len());
        for (id, mid, sid, cid, kind_str, _) in to_evict {
            evicted_ids.push(id);
            if let Ok(kind) = kind_str.parse::<ArtworkKind>() {
                let rel_dir = if let Some(m) = mid {
                    Some(owner_rel_dir_for_media(m))
                } else if let Some(s) = sid {
                    season_map
                        .get(&s)
                        .map(|&(m, sn)| owner_rel_dir_for_season(m, sn))
                } else {
                    cid.map(owner_rel_dir_for_collection)
                };
                if let Some(dir) = rel_dir {
                    targets.push((dir, kind));
                }
            }
        }

        let root = self.inner.media_cover_dir.clone();
        let cancel_fs = cancel.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for (dir, kind) in targets {
                if cancel_fs.is_cancelled() {
                    break;
                }
                remove_kind_variants(&root, &dir, kind);
            }
        })
        .await;

        let count = evicted_ids.len() as u64;
        let now = Utc::now().fixed_offset();
        for chunk in evicted_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let ids = chunk.to_vec();
            self.inner
                .db
                .write_tx_retry(|tx| {
                    let ids = ids.clone();
                    Box::pin(async move {
                        media_artwork::Entity::update_many()
                            .col_expr(
                                media_artwork::Column::State,
                                sea_orm::sea_query::Expr::value("evicted"),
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
                                    Option::<DateTime<chrono::FixedOffset>>::None,
                                ),
                            )
                            .col_expr(
                                media_artwork::Column::UpdatedAt,
                                sea_orm::sea_query::Expr::value(now),
                            )
                            .filter(media_artwork::Column::Id.is_in(ids))
                            .filter(media_artwork::Column::State.eq("cached"))
                            .exec(tx)
                            .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }
        Ok(count)
    }
}
