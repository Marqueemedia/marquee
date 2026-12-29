//! In-transaction `media_artwork` slot synchronization and keyset-paginated catalog backfill.
//!
//! Owns `MediaArtworkLock`, `SeasonArtworkLock`, `CollectionArtworkLock`,
//! `sync_media_item_artwork_in_tx`, `sync_media_item_extra_artwork_in_tx`,
//! `sync_season_artwork_unlocked_tx`, `sync_collection_artwork_in_tx`,
//! `sync_single_artwork_slot_in_tx`, and `ArtworkService::backfill_missing_rows`.
//! Does *not* own read-only revision batch loaders (`artwork::revisions`) or HTTP fetching (`artwork::sync`).
//! Invariant: non-`Clone` witness tokens enforce per-owner PostgreSQL advisory locks at compile time.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;

use chrono::{DateTime, Utc};
use marquee_db::acquire_tx_advisory_locks;
use marquee_db::entities::{collections, media_artwork, media_items, seasons};
use marquee_domain::ArtworkKind;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

use super::{ArtworkOwnerKey, ArtworkService};

const BACKFILL_PAGE_SIZE: u64 = 500;

pub(super) fn sha256_hex(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

pub(super) fn normalize_source_url(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn owner_lock_key(
    media_item_id: Option<i64>,
    season_id: Option<i64>,
    collection_id: Option<i64>,
) -> String {
    if let Some(mid) = media_item_id {
        format!("media_artwork:media:{mid}")
    } else if let Some(sid) = season_id {
        format!("media_artwork:season:{sid}")
    } else if let Some(cid) = collection_id {
        format!("media_artwork:collection:{cid}")
    } else {
        "media_artwork:unknown".to_string()
    }
}

pub(crate) fn media_artwork_lock_key(media_item_id: i64) -> String {
    owner_lock_key(Some(media_item_id), None, None)
}

pub(crate) fn season_artwork_lock_key(season_id: i64) -> String {
    owner_lock_key(None, Some(season_id), None)
}

pub(crate) fn collection_artwork_lock_key(collection_id: i64) -> String {
    owner_lock_key(None, None, Some(collection_id))
}

/// Compile-time + debug-verified witness that `media_artwork:media:{id}` is held in `tx`
/// (or that `id` is a brand-new uncommitted `media_items` row inserted in `tx`).
pub(crate) struct MediaArtworkLock<'tx> {
    media_item_id: i64,
    _tx: PhantomData<&'tx DatabaseTransaction>,
}

impl<'tx> MediaArtworkLock<'tx> {
    pub(crate) fn from_acquired_keys<S: AsRef<str>>(
        _tx: &'tx DatabaseTransaction,
        media_item_id: i64,
        acquired_keys: &[S],
    ) -> Self {
        let expected = media_artwork_lock_key(media_item_id);
        debug_assert!(
            acquired_keys.iter().any(|k| k.as_ref() == expected),
            "MediaArtworkLock::from_acquired_keys missing `{expected}` in upfront lock batch"
        );
        Self {
            media_item_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn for_uncommitted_insert(
        _tx: &'tx DatabaseTransaction,
        media_item_id: i64,
    ) -> Self {
        Self {
            media_item_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn media_item_id(&self) -> i64 {
        self.media_item_id
    }
}

/// Compile-time + debug-verified witness that `media_artwork:season:{id}` is held in `tx`
/// (or that `id` is a brand-new uncommitted `seasons` row inserted in `tx`).
pub(crate) struct SeasonArtworkLock<'tx> {
    season_id: i64,
    _tx: PhantomData<&'tx DatabaseTransaction>,
}

impl<'tx> SeasonArtworkLock<'tx> {
    pub(crate) fn from_acquired_keys<S: AsRef<str>>(
        _tx: &'tx DatabaseTransaction,
        season_id: i64,
        acquired_keys: &[S],
    ) -> Self {
        let expected = season_artwork_lock_key(season_id);
        debug_assert!(
            acquired_keys.iter().any(|k| k.as_ref() == expected),
            "SeasonArtworkLock::from_acquired_keys missing `{expected}` in upfront lock batch"
        );
        Self {
            season_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn from_prelocked_season_ids(
        _tx: &'tx DatabaseTransaction,
        season_id: i64,
        prelocked_season_ids: &HashSet<i64>,
    ) -> Self {
        debug_assert!(
            prelocked_season_ids.contains(&season_id),
            "SeasonArtworkLock::from_prelocked_season_ids missing season_id={season_id}"
        );
        Self {
            season_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn for_uncommitted_insert(_tx: &'tx DatabaseTransaction, season_id: i64) -> Self {
        Self {
            season_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn season_id(&self) -> i64 {
        self.season_id
    }
}

/// Compile-time + debug-verified witness that `media_artwork:collection:{id}` is held in `tx`
/// (or that `id` is a brand-new uncommitted `collections` row inserted in `tx`).
pub(crate) struct CollectionArtworkLock<'tx> {
    collection_id: i64,
    _tx: PhantomData<&'tx DatabaseTransaction>,
}

impl<'tx> CollectionArtworkLock<'tx> {
    pub(crate) fn from_acquired_keys<S: AsRef<str>>(
        _tx: &'tx DatabaseTransaction,
        collection_id: i64,
        acquired_keys: &[S],
    ) -> Self {
        let expected = collection_artwork_lock_key(collection_id);
        debug_assert!(
            acquired_keys.iter().any(|k| k.as_ref() == expected),
            "CollectionArtworkLock::from_acquired_keys missing `{expected}` in upfront lock batch"
        );
        Self {
            collection_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn for_uncommitted_insert(
        _tx: &'tx DatabaseTransaction,
        collection_id: i64,
    ) -> Self {
        Self {
            collection_id,
            _tx: PhantomData,
        }
    }

    pub(crate) fn collection_id(&self) -> i64 {
        self.collection_id
    }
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
    let lock_key = media_artwork_lock_key(media_item_id);
    let lock_refs = [lock_key.as_str()];
    acquire_tx_advisory_locks(tx, &lock_refs).await?;
    let lock = MediaArtworkLock::from_acquired_keys(tx, media_item_id, &lock_refs);
    sync_media_item_artwork_unlocked_tx(tx, &lock, poster_url, backdrop_url, now).await
}

/// Caller must prove ownership of [`media_artwork_lock_key`] (or uncommitted insert) via [`MediaArtworkLock`].
pub(crate) async fn sync_media_item_artwork_unlocked_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &MediaArtworkLock<'tx>,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let media_item_id = lock.media_item_id();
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
#[cfg(test)]
pub(crate) async fn sync_media_item_extra_artwork_in_tx(
    tx: &DatabaseTransaction,
    media_item_id: i64,
    banner_url: Option<&str>,
    clearlogo_url: Option<&str>,
    clear_missing: bool,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let lock_key = media_artwork_lock_key(media_item_id);
    let lock_refs = [lock_key.as_str()];
    acquire_tx_advisory_locks(tx, &lock_refs).await?;
    let lock = MediaArtworkLock::from_acquired_keys(tx, media_item_id, &lock_refs);
    sync_media_item_extra_artwork_unlocked_tx(
        tx,
        &lock,
        banner_url,
        clearlogo_url,
        clear_missing,
        now,
    )
    .await
}

/// Caller must prove ownership of [`media_artwork_lock_key`] via [`MediaArtworkLock`].
pub(crate) async fn sync_media_item_extra_artwork_unlocked_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &MediaArtworkLock<'tx>,
    banner_url: Option<&str>,
    clearlogo_url: Option<&str>,
    clear_missing: bool,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let media_item_id = lock.media_item_id();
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
/// Caller must prove ownership of [`season_artwork_lock_key`] (or uncommitted insert) via [`SeasonArtworkLock`].
pub(crate) async fn sync_season_artwork_unlocked_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &SeasonArtworkLock<'tx>,
    poster_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let season_id = lock.season_id();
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
/// Re-verifies the live parent row and URLs inside `tx` so concurrent deletes/rematches never
/// trigger FK violations or resurrect stale URLs.
pub(super) async fn sync_single_artwork_slot_in_tx(
    tx: &DatabaseTransaction,
    owner: ArtworkOwnerKey,
    kind: ArtworkKind,
    _url: &str,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let (media_item_id, season_id, collection_id) = match owner {
        ArtworkOwnerKey::Media(mid) => (Some(mid), None, None),
        ArtworkOwnerKey::Season { season_id: sid, .. } => (None, Some(sid), None),
        ArtworkOwnerKey::Collection(cid) => (None, None, Some(cid)),
    };
    let lock_key = owner_lock_key(media_item_id, season_id, collection_id);
    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

    let (effective_kind, live_url_opt, existing) = match owner {
        ArtworkOwnerKey::Media(mid) => {
            let Some(item) = media_items::Entity::find_by_id(mid).one(tx).await? else {
                return Ok(false);
            };
            let existing = media_artwork::Entity::find()
                .filter(media_artwork::Column::MediaItemId.eq(mid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(tx)
                .await?;
            let live_url = match kind {
                ArtworkKind::Poster => item.poster_url,
                ArtworkKind::Fanart => item.backdrop_url,
                ArtworkKind::Banner | ArtworkKind::Clearlogo => {
                    // Extra artwork URLs live in `media_artwork` itself; never re-insert a
                    // deleted slot or clobber a newer `source_url_hash` from a stale prefetch.
                    return Ok(existing.is_some_and(|r| r.state == "pending"));
                }
            };
            (kind, live_url, existing)
        }
        ArtworkOwnerKey::Season { season_id: sid, .. } => {
            let Some(season) = seasons::Entity::find_by_id(sid).one(tx).await? else {
                return Ok(false);
            };
            let existing = media_artwork::Entity::find()
                .filter(media_artwork::Column::SeasonId.eq(sid))
                .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                .one(tx)
                .await?;
            (ArtworkKind::Poster, season.poster_url, existing)
        }
        ArtworkOwnerKey::Collection(cid) => {
            let Some(col) = collections::Entity::find_by_id(cid).one(tx).await? else {
                return Ok(false);
            };
            let existing = media_artwork::Entity::find()
                .filter(media_artwork::Column::CollectionId.eq(cid))
                .filter(media_artwork::Column::Kind.eq(kind.as_str()))
                .one(tx)
                .await?;
            let live_url = match kind {
                ArtworkKind::Poster => col.poster_url,
                ArtworkKind::Fanart => col.backdrop_url,
                _ => return Ok(false),
            };
            (kind, live_url, existing)
        }
    };
    upsert_or_delete_slot_in_tx(
        tx,
        existing,
        media_item_id,
        season_id,
        collection_id,
        effective_kind,
        live_url_opt.as_deref(),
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
    let lock_key = collection_artwork_lock_key(collection_id);
    let lock_refs = [lock_key.as_str()];
    acquire_tx_advisory_locks(tx, &lock_refs).await?;
    let lock = CollectionArtworkLock::from_acquired_keys(tx, collection_id, &lock_refs);
    sync_collection_artwork_unlocked_tx(tx, &lock, poster_url, backdrop_url, now).await
}

/// Caller must prove ownership of [`collection_artwork_lock_key`] (or uncommitted insert) via [`CollectionArtworkLock`].
pub(crate) async fn sync_collection_artwork_unlocked_tx<'tx>(
    tx: &'tx DatabaseTransaction,
    lock: &CollectionArtworkLock<'tx>,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    now: DateTime<chrono::FixedOffset>,
) -> Result<bool, CoreError> {
    let collection_id = lock.collection_id();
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

impl ArtworkService {
    /// Keyset-paginated, `select_only()` backfill of missing/changed `media_artwork` rows for
    /// existing catalog items, seasons, and collections. Skips already-current slots on `ReadDb`
    /// so repeated runs open zero unnecessary write transactions.
    pub(super) async fn backfill_missing_rows(
        &self,
        include_seasons: bool,
        cancel: &CancellationToken,
    ) -> Result<u64, CoreError> {
        let now = Utc::now().fixed_offset();
        let conn = self.inner.db.read().conn();
        let mut created = 0u64;

        // 1. Media items
        let mut last_id = 0i64;
        while !cancel.is_cancelled() {
            let page: Vec<(i64, Option<String>, Option<String>)> = media_items::Entity::find()
                .select_only()
                .column(media_items::Column::Id)
                .column(media_items::Column::PosterUrl)
                .column(media_items::Column::BackdropUrl)
                .filter(media_items::Column::Id.gt(last_id))
                .order_by_asc(media_items::Column::Id)
                .limit(BACKFILL_PAGE_SIZE)
                .into_tuple()
                .all(conn)
                .await?;
            if page.is_empty() {
                break;
            }
            last_id = page.last().map(|r| r.0).unwrap_or(last_id);
            let ids: Vec<i64> = page.iter().map(|r| r.0).collect();
            let existing: HashMap<(i64, String), String> = media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::MediaItemId)
                .column(media_artwork::Column::Kind)
                .column(media_artwork::Column::SourceUrlHash)
                .filter(media_artwork::Column::MediaItemId.is_in(ids))
                .into_tuple::<(Option<i64>, String, String)>()
                .all(conn)
                .await?
                .into_iter()
                .filter_map(|(mid, kind, hash)| mid.map(|m| ((m, kind), hash)))
                .collect();

            let diffs: Vec<(i64, Option<String>, Option<String>)> = page
                .into_iter()
                .filter(|(id, poster, backdrop)| {
                    let poster_diff = match normalize_source_url(poster.as_deref()) {
                        Some(u) => existing.get(&(*id, "poster".into())) != Some(&sha256_hex(u)),
                        None => existing.contains_key(&(*id, "poster".into())),
                    };
                    let fanart_diff = match normalize_source_url(backdrop.as_deref()) {
                        Some(u) => existing.get(&(*id, "fanart".into())) != Some(&sha256_hex(u)),
                        None => existing.contains_key(&(*id, "fanart".into())),
                    };
                    poster_diff || fanart_diff
                })
                .collect();

            for chunk in diffs.chunks(100) {
                if cancel.is_cancelled() {
                    return Ok(created);
                }
                let chunk_vec = chunk.to_vec();
                created += self
                    .inner
                    .db
                    .write_tx_retry(|tx| {
                        let chunk_vec = chunk_vec.clone();
                        Box::pin(async move {
                            let lock_keys: Vec<String> = chunk_vec
                                .iter()
                                .map(|(id, _, _)| media_artwork_lock_key(*id))
                                .collect();
                            let lock_refs: Vec<&str> =
                                lock_keys.iter().map(String::as_str).collect();
                            acquire_tx_advisory_locks(tx, &lock_refs).await?;
                            let chunk_ids: Vec<i64> = chunk_vec.iter().map(|(id, _, _)| *id).collect();
                            let live_items: Vec<(i64, Option<String>, Option<String>)> =
                                media_items::Entity::find()
                                    .select_only()
                                    .column(media_items::Column::Id)
                                    .column(media_items::Column::PosterUrl)
                                    .column(media_items::Column::BackdropUrl)
                                    .filter(media_items::Column::Id.is_in(chunk_ids))
                                    .order_by_asc(media_items::Column::Id)
                                    .into_tuple()
                                    .all(tx)
                                    .await?;
                            let mut c = 0u64;
                            for (id, poster, backdrop) in live_items {
                                let lock =
                                    MediaArtworkLock::from_acquired_keys(tx, id, &lock_keys);
                                if sync_media_item_artwork_unlocked_tx(
                                    tx,
                                    &lock,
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
            }
        }

        // 2. Seasons
        if include_seasons {
            let mut last_id = 0i64;
            while !cancel.is_cancelled() {
                let page: Vec<(i64, Option<String>)> = seasons::Entity::find()
                    .select_only()
                    .column(seasons::Column::Id)
                    .column(seasons::Column::PosterUrl)
                    .filter(seasons::Column::Id.gt(last_id))
                    .order_by_asc(seasons::Column::Id)
                    .limit(BACKFILL_PAGE_SIZE)
                    .into_tuple()
                    .all(conn)
                    .await?;
                if page.is_empty() {
                    break;
                }
                last_id = page.last().map(|r| r.0).unwrap_or(last_id);
                let ids: Vec<i64> = page.iter().map(|r| r.0).collect();
                let existing: HashMap<i64, String> = media_artwork::Entity::find()
                    .select_only()
                    .column(media_artwork::Column::SeasonId)
                    .column(media_artwork::Column::SourceUrlHash)
                    .filter(media_artwork::Column::SeasonId.is_in(ids))
                    .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
                    .into_tuple::<(Option<i64>, String)>()
                    .all(conn)
                    .await?
                    .into_iter()
                    .filter_map(|(sid, hash)| sid.map(|s| (s, hash)))
                    .collect();

                let diffs: Vec<(i64, Option<String>)> = page
                    .into_iter()
                    .filter(|(sid, poster)| match normalize_source_url(poster.as_deref()) {
                        Some(u) => existing.get(sid) != Some(&sha256_hex(u)),
                        None => existing.contains_key(sid),
                    })
                    .collect();

                for chunk in diffs.chunks(100) {
                    if cancel.is_cancelled() {
                        return Ok(created);
                    }
                    let chunk_vec = chunk.to_vec();
                    created += self
                        .inner
                        .db
                        .write_tx_retry(|tx| {
                            let chunk_vec = chunk_vec.clone();
                            Box::pin(async move {
                                let lock_keys: Vec<String> = chunk_vec
                                    .iter()
                                    .map(|(sid, _)| season_artwork_lock_key(*sid))
                                    .collect();
                                let lock_refs: Vec<&str> =
                                    lock_keys.iter().map(String::as_str).collect();
                                acquire_tx_advisory_locks(tx, &lock_refs).await?;
                                let chunk_ids: Vec<i64> =
                                    chunk_vec.iter().map(|(sid, _)| *sid).collect();
                                let live_seasons: Vec<(i64, Option<String>)> =
                                    seasons::Entity::find()
                                        .select_only()
                                        .column(seasons::Column::Id)
                                        .column(seasons::Column::PosterUrl)
                                        .filter(seasons::Column::Id.is_in(chunk_ids))
                                        .order_by_asc(seasons::Column::Id)
                                        .into_tuple()
                                        .all(tx)
                                        .await?;
                                let mut c = 0u64;
                                for (sid, poster) in live_seasons {
                                    let lock = SeasonArtworkLock::from_acquired_keys(
                                        tx, sid, &lock_keys,
                                    );
                                    if sync_season_artwork_unlocked_tx(
                                        tx,
                                        &lock,
                                        poster.as_deref(),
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
                }
            }
        }

        // 3. Collections
        let mut last_id = 0i64;
        while !cancel.is_cancelled() {
            let page: Vec<(i64, Option<String>, Option<String>)> = collections::Entity::find()
                .select_only()
                .column(collections::Column::Id)
                .column(collections::Column::PosterUrl)
                .column(collections::Column::BackdropUrl)
                .filter(collections::Column::Id.gt(last_id))
                .order_by_asc(collections::Column::Id)
                .limit(BACKFILL_PAGE_SIZE)
                .into_tuple()
                .all(conn)
                .await?;
            if page.is_empty() {
                break;
            }
            last_id = page.last().map(|r| r.0).unwrap_or(last_id);
            let ids: Vec<i64> = page.iter().map(|r| r.0).collect();
            let existing: HashMap<(i64, String), String> = media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::CollectionId)
                .column(media_artwork::Column::Kind)
                .column(media_artwork::Column::SourceUrlHash)
                .filter(media_artwork::Column::CollectionId.is_in(ids))
                .into_tuple::<(Option<i64>, String, String)>()
                .all(conn)
                .await?
                .into_iter()
                .filter_map(|(cid, kind, hash)| cid.map(|c| ((c, kind), hash)))
                .collect();

            let diffs: Vec<(i64, Option<String>, Option<String>)> = page
                .into_iter()
                .filter(|(id, poster, backdrop)| {
                    let poster_diff = match normalize_source_url(poster.as_deref()) {
                        Some(u) => existing.get(&(*id, "poster".into())) != Some(&sha256_hex(u)),
                        None => existing.contains_key(&(*id, "poster".into())),
                    };
                    let fanart_diff = match normalize_source_url(backdrop.as_deref()) {
                        Some(u) => existing.get(&(*id, "fanart".into())) != Some(&sha256_hex(u)),
                        None => existing.contains_key(&(*id, "fanart".into())),
                    };
                    poster_diff || fanart_diff
                })
                .collect();

            for chunk in diffs.chunks(100) {
                if cancel.is_cancelled() {
                    return Ok(created);
                }
                let chunk_vec = chunk.to_vec();
                created += self
                    .inner
                    .db
                    .write_tx_retry(|tx| {
                        let chunk_vec = chunk_vec.clone();
                        Box::pin(async move {
                            let lock_keys: Vec<String> = chunk_vec
                                .iter()
                                .map(|(cid, _, _)| collection_artwork_lock_key(*cid))
                                .collect();
                            let lock_refs: Vec<&str> =
                                lock_keys.iter().map(String::as_str).collect();
                            acquire_tx_advisory_locks(tx, &lock_refs).await?;
                            let chunk_ids: Vec<i64> =
                                chunk_vec.iter().map(|(cid, _, _)| *cid).collect();
                            let live_cols: Vec<(i64, Option<String>, Option<String>)> =
                                collections::Entity::find()
                                    .select_only()
                                    .column(collections::Column::Id)
                                    .column(collections::Column::PosterUrl)
                                    .column(collections::Column::BackdropUrl)
                                    .filter(collections::Column::Id.is_in(chunk_ids))
                                    .order_by_asc(collections::Column::Id)
                                    .into_tuple()
                                    .all(tx)
                                    .await?;
                            let mut c = 0u64;
                            for (cid, poster, backdrop) in live_cols {
                                let lock = CollectionArtworkLock::from_acquired_keys(
                                    tx, cid, &lock_keys,
                                );
                                if sync_collection_artwork_unlocked_tx(
                                    tx,
                                    &lock,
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
            }
        }

        Ok(created)
    }
}
