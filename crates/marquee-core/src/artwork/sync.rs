//! Artwork fetch/decode/persist execution and soft-cap eviction (`enforce_soft_max_mb`).
//!
//! Owns `process_artwork_row`, `ProcessRowOutcome`, `enforce_soft_max_mb`, `resolve_owner_rel_dir`,
//! and `resolve_variant_rel_path`. Does *not* own in-TX slot upserts (`artwork::slots`), read-only
//! revision loaders (`artwork::revisions`), or job scheduling (`artwork::jobs`).
//! Invariants: never holds DB write TXs across HTTP/decode/FS; guards per-row work with
//! `active_slots`; checks `cache_epoch` and locks row (`lock_exclusive_pg`) before committing;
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

pub(super) struct ResolvedOwnerSlot {
    pub(super) rel_dir: PathBuf,
    pub(super) season_key: Option<(i64, i32)>,
}

pub(super) async fn resolve_owner_slot(
    conn: &DatabaseConnection,
    row: &media_artwork::Model,
) -> Result<Option<ResolvedOwnerSlot>, CoreError> {
    if let Some(mid) = row.media_item_id {
        return Ok(Some(ResolvedOwnerSlot {
            rel_dir: owner_rel_dir_for_media(mid),
            season_key: None,
        }));
    }
    if let Some(sid) = row.season_id {
        let season = seasons::Entity::find_by_id(sid).one(conn).await?;
        return Ok(season.map(|s| ResolvedOwnerSlot {
            rel_dir: owner_rel_dir_for_season(s.media_item_id, s.season_number),
            season_key: Some((s.media_item_id, s.season_number)),
        }));
    }
    if let Some(cid) = row.collection_id {
        return Ok(Some(ResolvedOwnerSlot {
            rel_dir: owner_rel_dir_for_collection(cid),
            season_key: None,
        }));
    }
    Ok(None)
}

pub(super) async fn resolve_owner_rel_dir(
    conn: &DatabaseConnection,
    row: &media_artwork::Model,
) -> Result<Option<PathBuf>, CoreError> {
    Ok(resolve_owner_slot(conn, row).await?.map(|s| s.rel_dir))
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

struct ActiveSlotGuard {
    service: ArtworkService,
    slot_key: (PathBuf, ArtworkKind),
}

impl Drop for ActiveSlotGuard {
    fn drop(&mut self) {
        self.service
            .inner
            .active_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.slot_key);
    }
}

async fn has_other_cached_row_for_slot(
    conn: &DatabaseConnection,
    row: &media_artwork::Model,
    kind: ArtworkKind,
    season_key: Option<(i64, i32)>,
) -> Result<bool, CoreError> {
    if let Some(mid) = row.media_item_id {
        let found = media_artwork::Entity::find()
            .select_only()
            .column(media_artwork::Column::Id)
            .filter(media_artwork::Column::MediaItemId.eq(mid))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .filter(media_artwork::Column::State.eq("cached"))
            .filter(media_artwork::Column::Id.ne(row.id))
            .one(conn)
            .await?;
        return Ok(found.is_some());
    }
    if let Some(cid) = row.collection_id {
        let found = media_artwork::Entity::find()
            .select_only()
            .column(media_artwork::Column::Id)
            .filter(media_artwork::Column::CollectionId.eq(cid))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .filter(media_artwork::Column::State.eq("cached"))
            .filter(media_artwork::Column::Id.ne(row.id))
            .one(conn)
            .await?;
        return Ok(found.is_some());
    }
    if row.season_id.is_some() {
        let Some((media_item_id, season_number)) = season_key else {
            return Ok(false);
        };
        let sibling_season_ids: Vec<i64> = seasons::Entity::find()
            .select_only()
            .column(seasons::Column::Id)
            .filter(seasons::Column::MediaItemId.eq(media_item_id))
            .filter(seasons::Column::SeasonNumber.eq(season_number))
            .into_tuple::<i64>()
            .all(conn)
            .await?;
        if sibling_season_ids.is_empty() {
            return Ok(false);
        }
        let found = media_artwork::Entity::find()
            .select_only()
            .column(media_artwork::Column::Id)
            .filter(media_artwork::Column::SeasonId.is_in(sibling_season_ids))
            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
            .filter(media_artwork::Column::State.eq("cached"))
            .filter(media_artwork::Column::Id.ne(row.id))
            .one(conn)
            .await?;
        return Ok(found.is_some());
    }
    Ok(false)
}

impl ArtworkService {
    /// Downloads, validates, encodes, atomically stores, and records the result for one
    /// `media_artwork` row. Never holds a DB write transaction open across HTTP or decoding.
    /// Guards active disk writes by canonical `(owner_rel_dir, kind)` slot so recreated season
    /// rows targeting the same disk path never overlap.
    pub(super) async fn process_artwork_row(
        &self,
        row: media_artwork::Model,
        cancel: &CancellationToken,
        export_sidecar: bool,
    ) -> Result<ProcessRowOutcome, CoreError> {
        if cancel.is_cancelled() {
            return Ok(ProcessRowOutcome::Cancelled);
        }
        let Ok(kind) = row.kind.parse::<ArtworkKind>() else {
            return Ok(ProcessRowOutcome::Skipped);
        };
        let Some(owner_slot) = resolve_owner_slot(self.inner.db.read().conn(), &row).await? else {
            return Ok(ProcessRowOutcome::Skipped);
        };
        let owner_rel_dir = owner_slot.rel_dir;
        let owner_season_key = owner_slot.season_key;
        let slot_key = (owner_rel_dir.clone(), kind);
        let acquired = self
            .inner
            .active_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(slot_key.clone());
        if !acquired {
            return Ok(ProcessRowOutcome::AlreadyActive);
        }
        let _guard = ActiveSlotGuard {
            service: self.clone(),
            slot_key,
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
                    if export_sidecar {
                        self.export_sidecars_for_cached_row(&row, kind).await;
                    }
                    Ok(ProcessRowOutcome::Cached)
                } else {
                    // Only delete disk files if no other live row owns this slot path as `cached`.
                    let other_cached = has_other_cached_row_for_slot(
                        self.inner.db.read().conn(),
                        &row,
                        kind,
                        owner_season_key,
                    )
                    .await
                    .unwrap_or(true);
                    if !other_cached {
                        let root = self.inner.media_cover_dir.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            remove_kind_variants(&root, &owner_rel_dir, kind);
                        })
                        .await;
                    }
                    Ok(ProcessRowOutcome::Skipped)
                }
            }
            Err(ArtworkFetchError::Cancelled) => Ok(ProcessRowOutcome::Cancelled),
            Err(err) => {
                let permanent = err.is_permanent();
                let redacted = err.redacted_message();
                let row_id = row.id;
                let source_hash = row.source_url_hash.clone();
                let epoch_ref = self.inner.cache_epoch.clone();
                self.inner
                    .db
                    .write_tx_retry(|tx| {
                        let source_hash = source_hash.clone();
                        let redacted = redacted.clone();
                        let epoch_ref = epoch_ref.clone();
                        Box::pin(async move {
                            if epoch_ref.load(Ordering::Acquire) != epoch_at_start {
                                return Ok::<(), CoreError>(());
                            }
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
    /// the configured soft cap. Processes in bounded chunks: acquires slot guards, commits
    /// `state = 'evicted'` FIRST (verifying `state = 'cached'`, `cached_at`, and `source_url_hash`
    /// under `ORDER BY id ASC FOR UPDATE`), then deletes disk files strictly for transitioned rows.
    pub async fn enforce_soft_max_mb(
        &self,
        max_mb: u64,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        if max_mb == 0 || cancel.is_cancelled() {
            return Ok(0);
        }
        let max_bytes = max_mb.saturating_mul(1024 * 1024);
        let conn = self.inner.db.read().conn();
        type EvictionCandidateRow = (
            i64,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            String,
            i64,
            Option<DateTime<chrono::FixedOffset>>,
            String,
        );
        let rows: Vec<EvictionCandidateRow> =
            media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::Id)
                .column(media_artwork::Column::MediaItemId)
                .column(media_artwork::Column::SeasonId)
                .column(media_artwork::Column::CollectionId)
                .column(media_artwork::Column::Kind)
                .column(media_artwork::Column::ByteSize)
                .column(media_artwork::Column::CachedAt)
                .column(media_artwork::Column::SourceUrlHash)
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
        let mut total_evicted = 0u64;
        for chunk in to_evict.chunks(100) {
            if cancel.is_cancelled() {
                break;
            }
            type EvictionExpected = (
                Option<DateTime<chrono::FixedOffset>>,
                String,
                Option<(PathBuf, ArtworkKind)>,
            );
            let mut guards = Vec::with_capacity(chunk.len());
            let mut expected: HashMap<i64, EvictionExpected> = HashMap::with_capacity(chunk.len());
            for (id, mid, sid, cid, kind_str, _, cached_at, url_hash) in chunk {
                let slot_opt = kind_str.parse::<ArtworkKind>().ok().and_then(|kind| {
                    let dir = if let Some(m) = mid {
                        Some(owner_rel_dir_for_media(*m))
                    } else if let Some(s) = sid {
                        season_map
                            .get(s)
                            .map(|&(m, sn)| owner_rel_dir_for_season(m, sn))
                    } else {
                        cid.map(owner_rel_dir_for_collection)
                    }?;
                    Some((dir, kind))
                });
                if let Some(ref slot_key) = slot_opt {
                    let acquired = self
                        .inner
                        .active_slots
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(slot_key.clone());
                    if !acquired {
                        continue;
                    }
                    guards.push(ActiveSlotGuard {
                        service: self.clone(),
                        slot_key: slot_key.clone(),
                    });
                }
                expected.insert(*id, (*cached_at, url_hash.clone(), slot_opt));
            }
            if expected.is_empty() {
                continue;
            }
            let mut candidate_ids: Vec<i64> = expected.keys().copied().collect();
            candidate_ids.sort_unstable();
            let now = Utc::now().fixed_offset();

            let expected_for_tx: HashMap<i64, (Option<DateTime<chrono::FixedOffset>>, String)> =
                expected
                    .iter()
                    .map(|(id, (ca, h, _))| (*id, (*ca, h.clone())))
                    .collect();
            let confirmed_ids: Vec<i64> = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let candidate_ids = candidate_ids.clone();
                    let expected_for_tx = expected_for_tx.clone();
                    Box::pin(async move {
                        let locked = media_artwork::Entity::find()
                            .filter(media_artwork::Column::Id.is_in(candidate_ids))
                            .order_by_asc(media_artwork::Column::Id)
                            .lock_exclusive_pg(tx)
                            .all(tx)
                            .await?;
                        let mut to_update = Vec::new();
                        for row in locked {
                            if row.state != "cached" {
                                continue;
                            }
                            if let Some((exp_cached_at, exp_hash)) = expected_for_tx.get(&row.id)
                                && row.cached_at == *exp_cached_at
                                && row.source_url_hash == *exp_hash
                            {
                                to_update.push(row.id);
                            }
                        }
                        if to_update.is_empty() {
                            return Ok::<Vec<i64>, CoreError>(Vec::new());
                        }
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
                            .filter(media_artwork::Column::Id.is_in(to_update.clone()))
                            .exec(tx)
                            .await?;
                        Ok(to_update)
                    })
                })
                .await?;

            total_evicted += confirmed_ids.len() as u64;
            let targets: Vec<(PathBuf, ArtworkKind)> = confirmed_ids
                .into_iter()
                .filter_map(|id| expected.remove(&id).and_then(|(_, _, slot)| slot))
                .collect();
            if !targets.is_empty() {
                let root = self.inner.media_cover_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    for (dir, kind) in targets {
                        remove_kind_variants(&root, &dir, kind);
                    }
                })
                .await;
            }
            drop(guards);
        }
        Ok(total_evicted)
    }
}
