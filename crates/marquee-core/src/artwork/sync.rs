//! Artwork DB synchronization, revision batch loaders, and fetch/persist execution.
//!
//! Owns in-transaction `media_artwork` upserts (`sync_media_item_artwork_in_tx`,
//! `sync_season_artwork_in_tx`, `sync_collection_artwork_in_tx`), chunked read-only revision
//! loaders (`load_media_artwork_revs_conn`, `load_season_poster_revs_conn`,
//! `load_collection_artwork_revs_conn`), and `ArtworkService::process_artwork_row` /
//! `enforce_soft_max_mb`.
//! Does *not* own HTTP routes (`marquee-server`) or background scheduling (`artwork::jobs`).
//! Invariants: never holds a DB write TX across outbound HTTP or image decoding; never pollutes
//! `outbox_events`; caps failure backoff between 15m and 7d.

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, Duration, Utc};
use marquee_db::entities::{collections, media_artwork, seasons};
use marquee_domain::{ArtworkKind, ArtworkVariant, short_revision_from_hash};
use marquee_integrations::fetch_and_process_artwork;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, Set,
};
use sha2::{Digest, Sha256};

use crate::error::CoreError;

use super::storage::{
    collection_variant_rel, media_variant_rel, owner_rel_dir_for_collection,
    owner_rel_dir_for_media, owner_rel_dir_for_season, remove_kind_variants, season_variant_rel,
    write_variants_atomic,
};
use super::{ArtworkService, MediaArtworkRevs, SeasonPosterRev};

const SQL_IN_CHUNK_SIZE: usize = 500;
const RETRY_BACKOFF_SECS: &[i64] = &[900, 3_600, 21_600, 86_400, 604_800];
const PERMANENT_BACKOFF_SECS: i64 = 604_800;

pub(super) fn sha256_hex(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

fn normalize_source_url(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn retry_delay_secs(failure_count: i32, permanent: bool) -> i64 {
    if permanent {
        return PERMANENT_BACKOFF_SECS;
    }
    let idx = (failure_count.saturating_sub(1) as usize).min(RETRY_BACKOFF_SECS.len() - 1);
    RETRY_BACKOFF_SECS[idx]
}

/// Synchronizes `media_artwork` rows for a `media_items` owner's `poster` and `fanart` URLs
/// inside the caller's write transaction. Returns `true` if any row became `pending`.
pub(crate) async fn sync_media_item_artwork_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let mut pending_changed = false;
    for (kind, url_opt) in [
        (ArtworkKind::Poster, poster_url),
        (ArtworkKind::Fanart, backdrop_url),
    ] {
        let existing = media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.eq(media_item_id))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .one(tx)
            .await?;
        pending_changed |= upsert_or_delete_slot_in_tx(
            tx,
            existing,
            Some(media_item_id),
            None,
            None,
            kind,
            url_opt,
            now,
        )
        .await?;
    }
    Ok(pending_changed)
}

/// Synchronizes optional `banner` and `clearlogo` `media_artwork` rows for a `media_items` owner.
/// When `clear_missing` is `false` (normal refresh), `None` leaves the existing slot intact so a
/// partial provider response never wipes a previously discovered banner or clearlogo.
pub(crate) async fn sync_media_item_extra_artwork_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    banner_url: Option<&str>,
    clearlogo_url: Option<&str>,
    clear_missing: bool,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let mut pending_changed = false;
    for (kind, url_opt) in [
        (ArtworkKind::Banner, banner_url),
        (ArtworkKind::Clearlogo, clearlogo_url),
    ] {
        if normalize_source_url(url_opt).is_none() && !clear_missing {
            continue;
        }
        let existing = media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.eq(media_item_id))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .one(tx)
            .await?;
        pending_changed |= upsert_or_delete_slot_in_tx(
            tx,
            existing,
            Some(media_item_id),
            None,
            None,
            kind,
            url_opt,
            now,
        )
        .await?;
    }
    Ok(pending_changed)
}

/// Synchronizes `media_artwork` for a `seasons` row's `poster` URL inside the caller's write TX.
pub(crate) async fn sync_season_artwork_in_tx(
    tx: &DatabaseTransaction,
    season_id: i64,
    poster_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let existing = media_artwork::Entity::find()
        .filter(media_artwork::Column::SeasonId.eq(season_id))
        .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
        .one(tx)
        .await?;
    upsert_or_delete_slot_in_tx(
        tx,
        existing,
        None,
        Some(season_id),
        None,
        ArtworkKind::Poster,
        poster_url,
        now,
    )
    .await
}

/// Synchronizes `media_artwork` for a single `(owner, kind)` slot inside the caller's write TX
/// without touching sibling artwork slots (used by single-flight miss prefetch).
pub(super) async fn sync_single_artwork_slot_in_tx(
    tx: &DatabaseTransaction,
    owner: super::ArtworkOwnerKey,
    kind: ArtworkKind,
    url: &str,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let (existing, media_item_id, season_id, collection_id) = match owner {
        super::ArtworkOwnerKey::Media(mid) => (
            media_artwork::Entity::find()
                .filter(media_artwork::Column::MediaItemId.eq(mid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(tx)
                .await?,
            Some(mid),
            None,
            None,
        ),
        super::ArtworkOwnerKey::Season { season_id: sid, .. } => (
            media_artwork::Entity::find()
                .filter(media_artwork::Column::SeasonId.eq(sid))
                .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                .one(tx)
                .await?,
            None,
            Some(sid),
            None,
        ),
        super::ArtworkOwnerKey::Collection(cid) => (
            media_artwork::Entity::find()
                .filter(media_artwork::Column::CollectionId.eq(cid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(tx)
                .await?,
            None,
            None,
            Some(cid),
        ),
    };
    let effective_kind = if season_id.is_some() {
        ArtworkKind::Poster
    } else {
        kind
    };
    upsert_or_delete_slot_in_tx(
        tx,
        existing,
        media_item_id,
        season_id,
        collection_id,
        effective_kind,
        Some(url),
        now,
    )
    .await
}

/// Synchronizes `media_artwork` rows for a `collections` owner's `poster` and `fanart` URLs.
pub(crate) async fn sync_collection_artwork_in_tx(
    tx: &DatabaseTransaction,
    collection_id: i64,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let mut pending_changed = false;
    for (kind, url_opt) in [
        (ArtworkKind::Poster, poster_url),
        (ArtworkKind::Fanart, backdrop_url),
    ] {
        let existing = media_artwork::Entity::find()
            .filter(media_artwork::Column::CollectionId.eq(collection_id))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .one(tx)
            .await?;
        pending_changed |= upsert_or_delete_slot_in_tx(
            tx,
            existing,
            None,
            None,
            Some(collection_id),
            kind,
            url_opt,
            now,
        )
        .await?;
    }
    Ok(pending_changed)
}

#[allow(clippy::too_many_arguments)]
async fn upsert_or_delete_slot_in_tx(
    tx: &DatabaseTransaction,
    existing: Option<media_artwork::Model>,
    media_item_id: Option<i64>,
    season_id: Option<i64>,
    collection_id: Option<i64>,
    kind: ArtworkKind,
    raw_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let Some(url) = normalize_source_url(raw_url) else {
        if let Some(row) = existing {
            media_artwork::Entity::delete_by_id(row.id).exec(tx).await?;
        }
        return Ok(false);
    };
    let hash = sha256_hex(url);
    if let Some(row) = existing {
        if row.source_url_hash == hash {
            return Ok(row.state == "pending");
        }
        let mut active: media_artwork::ActiveModel = row.into();
        active.source_url = Set(url.to_string());
        active.source_url_hash = Set(hash);
        active.content_hash = Set(None);
        active.format = Set(None);
        active.width = Set(None);
        active.height = Set(None);
        active.byte_size = Set(0);
        active.variants_mask = Set(0);
        active.state = Set("pending".to_string());
        active.failure_count = Set(0);
        active.last_error = Set(None);
        active.next_retry_at = Set(None);
        active.cached_at = Set(None);
        active.updated_at = Set(now);
        active.update(tx).await?;
        return Ok(true);
    }
    media_artwork::ActiveModel {
        media_item_id: Set(media_item_id),
        season_id: Set(season_id),
        collection_id: Set(collection_id),
        kind: Set(kind.as_str().to_string()),
        source_url: Set(url.to_string()),
        source_url_hash: Set(hash),
        content_hash: Set(None),
        format: Set(None),
        width: Set(None),
        height: Set(None),
        byte_size: Set(0),
        variants_mask: Set(0),
        state: Set("pending".to_string()),
        failure_count: Set(0),
        last_error: Set(None),
        next_retry_at: Set(None),
        cached_at: Set(None),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    Ok(true)
}

/// Batch-loads cached artwork revisions and optional `banner`/`clearlogo` source URLs for
/// `media_items` using chunked 500-ID read-only `IN` queries.
pub(crate) async fn load_media_artwork_revs_conn(
    conn: &DatabaseConnection,
    media_item_ids: &[i64],
) -> Result<HashMap<i64, MediaArtworkRevs>, CoreError> {
    let mut out: HashMap<i64, MediaArtworkRevs> = HashMap::new();
    if media_item_ids.is_empty() {
        return Ok(out);
    }
    for chunk in media_item_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for row in rows {
            let Some(mid) = row.media_item_id else {
                continue;
            };
            let entry = out.entry(mid).or_default();
            let src_opt = normalize_source_url(Some(row.source_url.as_str())).map(str::to_string);
            match row.kind.as_str() {
                "banner" => {
                    entry.banner_url = src_opt;
                }
                "clearlogo" => {
                    entry.clearlogo_url = src_opt;
                }
                _ => {}
            }
            if row.state != "cached" {
                continue;
            }
            let Some(ch) = row.content_hash.as_deref() else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if rev.is_empty() {
                continue;
            }
            let ts = row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc);
            match row.kind.as_str() {
                "poster" => {
                    entry.poster_rev = Some(rev);
                    entry.poster_updated_at = Some(ts);
                }
                "fanart" => {
                    entry.backdrop_rev = Some(rev);
                    entry.backdrop_updated_at = Some(ts);
                }
                "banner" => {
                    entry.banner_rev = Some(rev);
                    entry.banner_updated_at = Some(ts);
                }
                "clearlogo" => {
                    entry.clearlogo_rev = Some(rev);
                    entry.clearlogo_updated_at = Some(ts);
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// Batch-loads cached season poster revisions keyed by `season_id` (`ReadDb`-only).
pub(crate) async fn load_season_poster_revs_conn(
    conn: &DatabaseConnection,
    season_ids: &[i64],
) -> Result<HashMap<i64, SeasonPosterRev>, CoreError> {
    let mut out: HashMap<i64, SeasonPosterRev> = HashMap::new();
    if season_ids.is_empty() {
        return Ok(out);
    }
    for chunk in season_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::SeasonId.is_in(chunk.to_vec()))
            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
            .filter(media_artwork::Column::State.eq("cached"))
            .all(conn)
            .await?;
        for row in rows {
            let (Some(sid), Some(ch)) = (row.season_id, row.content_hash.as_deref()) else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if !rev.is_empty() {
                out.insert(
                    sid,
                    SeasonPosterRev {
                        poster_rev: rev,
                        updated_at: row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc),
                    },
                );
            }
        }
    }
    Ok(out)
}

/// Batch-loads cached artwork revisions for `collections` (`ReadDb`-only).
pub(crate) async fn load_collection_artwork_revs_conn(
    conn: &DatabaseConnection,
    collection_ids: &[i64],
) -> Result<HashMap<i64, MediaArtworkRevs>, CoreError> {
    let mut out: HashMap<i64, MediaArtworkRevs> = HashMap::new();
    if collection_ids.is_empty() {
        return Ok(out);
    }
    for chunk in collection_ids.chunks(SQL_IN_CHUNK_SIZE) {
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::CollectionId.is_in(chunk.to_vec()))
            .filter(media_artwork::Column::State.eq("cached"))
            .all(conn)
            .await?;
        for row in rows {
            let (Some(cid), Some(ch)) = (row.collection_id, row.content_hash.as_deref()) else {
                continue;
            };
            let rev = short_revision_from_hash(ch);
            if rev.is_empty() {
                continue;
            }
            let ts = row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc);
            let entry = out.entry(cid).or_default();
            match row.kind.as_str() {
                "poster" => {
                    entry.poster_rev = Some(rev);
                    entry.poster_updated_at = Some(ts);
                }
                "fanart" => {
                    entry.backdrop_rev = Some(rev);
                    entry.backdrop_updated_at = Some(ts);
                }
                _ => {}
            }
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

pub(super) async fn resolve_variant_rel_path(
    conn: &DatabaseConnection,
    row: &media_artwork::Model,
    kind: ArtworkKind,
    variant: ArtworkVariant,
) -> Result<Option<PathBuf>, CoreError> {
    if let Some(mid) = row.media_item_id {
        return Ok(Some(media_variant_rel(mid, kind, variant)));
    }
    if let Some(sid) = row.season_id {
        let season = seasons::Entity::find_by_id(sid).one(conn).await?;
        return Ok(season.map(|s| season_variant_rel(s.media_item_id, s.season_number, variant)));
    }
    if let Some(cid) = row.collection_id {
        return Ok(Some(collection_variant_rel(cid, kind, variant)));
    }
    Ok(None)
}

impl ArtworkService {
    /// Downloads, validates, encodes, atomically stores, and records the result for one
    /// `media_artwork` row. Never holds a DB write transaction open across HTTP or decoding.
    pub(crate) async fn process_artwork_row(
        &self,
        row: media_artwork::Model,
    ) -> Result<bool, CoreError> {
        let Ok(kind) = row.kind.parse::<ArtworkKind>() else {
            return Ok(false);
        };
        let Some(owner_rel_dir) = resolve_owner_rel_dir(self.inner.db.read().conn(), &row).await? else {
            // Owner vanished concurrently; cascade or next sweep cleans up.
            return Ok(false);
        };

        let fetch_res = fetch_and_process_artwork(
            &self.inner.http_factory,
            &self.inner.http_resilience,
            &self.inner.decode_semaphore,
            &row.source_url,
            kind,
        )
        .await;

        let now = Utc::now().fixed_offset();
        match fetch_res {
            Ok(art) => {
                let root = self.inner.media_cover_dir.clone();
                let dir_rel = owner_rel_dir.clone();
                let variants = art.variants;
                tokio::task::spawn_blocking(move || {
                    write_variants_atomic(&root, &dir_rel, kind, &variants)
                })
                .await
                .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork write panicked: {e}")))??;

                let row_id = row.id;
                let source_hash = row.source_url_hash.clone();
                let content_hash = art.content_hash;
                let format = art.format.as_str().to_string();
                let width = i32::try_from(art.width).ok();
                let height = i32::try_from(art.height).ok();
                let byte_size = i64::try_from(art.total_bytes).unwrap_or(i64::MAX);
                let variants_mask = art.variants_mask;

                let committed = self
                    .inner
                    .db
                    .write_tx_retry(|tx| {
                        let source_hash = source_hash.clone();
                        let content_hash = content_hash.clone();
                        let format = format.clone();
                        Box::pin(async move {
                            let Some(current) = media_artwork::Entity::find_by_id(row_id)
                                .one(tx)
                                .await?
                            else {
                                return Ok::<bool, CoreError>(false);
                            };
                            // Guard against overwriting a newer URL change written while downloading.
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
                }
                Ok(true)
            }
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
                Ok(false)
            }
        }
    }

    /// Evicts oldest cached entries when `artwork_cache_max_mb > 0` and total cached bytes exceed
    /// the configured soft cap.
    pub(super) async fn enforce_soft_max_mb(&self, max_mb: u64) -> Result<u64, CoreError> {
        if max_mb == 0 {
            return Ok(0);
        }
        let max_bytes = max_mb.saturating_mul(1024 * 1024);
        let conn = self.inner.db.read().conn();
        let rows = media_artwork::Entity::find()
            .filter(media_artwork::Column::State.eq("cached"))
            .order_by_asc(media_artwork::Column::CachedAt)
            .order_by_asc(media_artwork::Column::Id)
            .all(conn)
            .await?;

        let mut total_bytes: u64 = rows.iter().map(|r| r.byte_size.max(0) as u64).sum();
        if total_bytes <= max_bytes {
            return Ok(0);
        }

        let mut evicted_rows = Vec::new();
        for row in rows {
            if total_bytes <= max_bytes {
                break;
            }
            total_bytes = total_bytes.saturating_sub(row.byte_size.max(0) as u64);
            if let Some(rel_dir) = resolve_owner_rel_dir(conn, &row).await?
                && let Ok(kind) = row.kind.parse::<ArtworkKind>()
            {
                let root = self.inner.media_cover_dir.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    remove_kind_variants(&root, &rel_dir, kind);
                })
                .await;
            }
            evicted_rows.push(row.id);
        }

        if evicted_rows.is_empty() {
            return Ok(0);
        }
        let count = evicted_rows.len() as u64;
        let now = Utc::now().fixed_offset();
        for chunk in evicted_rows.chunks(SQL_IN_CHUNK_SIZE) {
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
                                media_artwork::Column::ContentHash,
                                sea_orm::sea_query::Expr::value(Option::<String>::None),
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
                            .exec(tx)
                            .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;
        }
        Ok(count)
    }

    /// Backfills missing `media_artwork` rows for existing catalog items, seasons, and collections.
    pub(super) async fn backfill_missing_rows(
        &self,
        include_seasons: bool,
    ) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let conn = self.inner.db.read().conn();
        let mut created = 0u64;

        // 1. Media items
        let items: Vec<(i64, Option<String>, Option<String>)> =
            marquee_db::entities::media_items::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .filter(|m| {
                    normalize_source_url(m.poster_url.as_deref()).is_some()
                        || normalize_source_url(m.backdrop_url.as_deref()).is_some()
                })
                .map(|m| (m.id, m.poster_url, m.backdrop_url))
                .collect();
        for chunk in items.chunks(100) {
            let chunk_vec = chunk.to_vec();
            let inserted = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let mut c = 0u64;
                        for (id, poster, backdrop) in chunk_vec {
                            if sync_media_item_artwork_in_tx(
                                tx,
                                id,
                                poster.as_deref(),
                                backdrop.as_deref(),
                                now,
                            )
                            .await?
                            {
                                c += 1;
                            }
                        }
                        Ok::<u64, CoreError>(c)
                    })
                })
                .await?;
            created += inserted;
        }

        // 2. Seasons
        if include_seasons {
            let season_rows: Vec<(i64, Option<String>)> = seasons::Entity::find()
                .all(conn)
                .await?
                .into_iter()
                .filter(|s| normalize_source_url(s.poster_url.as_deref()).is_some())
                .map(|s| (s.id, s.poster_url))
                .collect();
            for chunk in season_rows.chunks(100) {
                let chunk_vec = chunk.to_vec();
                let inserted = self
                    .inner
                    .db
                    .write_tx_retry(|tx| {
                        let chunk_vec = chunk_vec.clone();
                        Box::pin(async move {
                            let mut c = 0u64;
                            for (sid, poster) in chunk_vec {
                                if sync_season_artwork_in_tx(tx, sid, poster.as_deref(), now)
                                    .await?
                                {
                                    c += 1;
                                }
                            }
                            Ok::<u64, CoreError>(c)
                        })
                    })
                    .await?;
                created += inserted;
            }
        }

        // 3. Collections
        let cols: Vec<(i64, Option<String>, Option<String>)> = collections::Entity::find()
            .all(conn)
            .await?
            .into_iter()
            .filter(|c| {
                normalize_source_url(c.poster_url.as_deref()).is_some()
                    || normalize_source_url(c.backdrop_url.as_deref()).is_some()
            })
            .map(|c| (c.id, c.poster_url, c.backdrop_url))
            .collect();
        for chunk in cols.chunks(100) {
            let chunk_vec = chunk.to_vec();
            let inserted = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let chunk_vec = chunk_vec.clone();
                    Box::pin(async move {
                        let mut c = 0u64;
                        for (cid, poster, backdrop) in chunk_vec {
                            if sync_collection_artwork_in_tx(
                                tx,
                                cid,
                                poster.as_deref(),
                                backdrop.as_deref(),
                                now,
                            )
                            .await?
                            {
                                c += 1;
                            }
                        }
                        Ok::<u64, CoreError>(c)
                    })
                })
                .await?;
            created += inserted;
        }

        Ok(created)
    }
}
