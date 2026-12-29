//! Instance-owned local artwork cache service (`ArtworkService`) for `media_cover/`.
//!
//! Owns `ArtworkService`, `ServedArtwork`, `ArtworkCacheStats`, `MediaArtworkRevs`,
//! `SeasonPosterRev`, single-flight read-only HTTP `GET` miss prefetching, admin stats/clear,
//! and housekeeping orphan pruning. Re-exports `JOB_ARTWORK_SYNC`, `ArtworkSyncJobHandler`, and
//! in-TX catalog sync/revision helpers.
//! Does *not* own HTTP routes (`marquee-server`) or upstream image decoding (`marquee-integrations`).
//! Invariants: zero `OnceLock` globals; `serve_*` methods touch `ReadDb` only, enforce `failed`
//! backoff, re-hydrate `'evicted'` rows on demand, and never write DB rows inside HTTP `GET`s.

mod jobs;
mod proxy;
mod revisions;
mod sidecar;
mod slots;
mod storage;
mod sync;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use marquee_db::DbPools;
use marquee_db::entities::{collections, media_artwork, media_items, seasons};
use marquee_domain::{ArtworkFormat, ArtworkKind, ArtworkVariant, short_revision_from_hash};
use marquee_integrations::{HttpClientFactory, HttpResilience};
use moka::future::Cache;
use sea_orm::sea_query::{Alias, Expr, Func};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::Serialize;
use tokio::sync::{Notify, Semaphore, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::settings::SettingsService;

pub use self::jobs::{ArtworkSyncJobHandler, JOB_ARTWORK_SYNC};
pub(crate) use self::revisions::{
    load_collection_artwork_revs_conn, load_media_artwork_revs_conn, load_season_poster_revs_conn,
};
pub use self::sidecar::SidecarExportSummary;
#[cfg(test)]
pub(crate) use self::slots::sync_media_item_extra_artwork_in_tx;
pub(crate) use self::slots::{
    CollectionArtworkLock, MediaArtworkLock, SeasonArtworkLock, collection_artwork_lock_key,
    media_artwork_lock_key, season_artwork_lock_key, sync_collection_artwork_in_tx,
    sync_collection_artwork_unlocked_tx, sync_media_item_artwork_in_tx,
    sync_media_item_artwork_unlocked_tx, sync_media_item_extra_artwork_unlocked_tx,
    sync_season_artwork_unlocked_tx,
};

const PREFETCH_QUEUE_CAPACITY: usize = 256;
const PREFETCH_WAIT_TIMEOUT: Duration = Duration::from_secs(4);
const DECODE_CONCURRENCY: usize = 2;
const PROXY_CACHE_MAX_BYTES: u64 = 32 * 1024 * 1024;
const PROXY_CACHE_TTL: Duration = Duration::from_secs(1800);

/// Canonical owner key for single-flight artwork prefetch requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtworkOwnerKey {
    Media(i64),
    Season {
        media_item_id: i64,
        season_id: i64,
        season_number: i32,
    },
    Collection(i64),
}

pub(super) struct InFlightGuard {
    in_flight: Arc<Mutex<InFlightPrefetchMap>>,
    key: Option<String>,
}

impl InFlightGuard {
    pub(super) fn new(in_flight: Arc<Mutex<InFlightPrefetchMap>>, key: String) -> Self {
        Self {
            in_flight,
            key: Some(key),
        }
    }

    pub(super) fn finish(&mut self, result: Result<(), String>) {
        let Some(key) = self.key.take() else {
            return;
        };
        let tx = self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Some(tx) = tx {
            let _ = tx.send(result);
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let tx = self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let Some(tx) = tx {
            let _ = tx.send(Err("Artwork prefetch aborted".to_string()));
        }
    }
}

pub(super) struct PrefetchRequest {
    pub(super) owner: ArtworkOwnerKey,
    pub(super) kind: ArtworkKind,
    pub(super) source_url: String,
    pub(super) guard: InFlightGuard,
}

/// Cached revision metadata returned alongside catalog/collection summaries.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaArtworkRevs {
    pub poster_rev: Option<String>,
    pub backdrop_rev: Option<String>,
    pub banner_rev: Option<String>,
    pub clearlogo_rev: Option<String>,
    pub banner_url: Option<String>,
    pub clearlogo_url: Option<String>,
    pub poster_updated_at: Option<DateTime<Utc>>,
    pub backdrop_updated_at: Option<DateTime<Utc>>,
    pub banner_updated_at: Option<DateTime<Utc>>,
    pub clearlogo_updated_at: Option<DateTime<Utc>>,
}

/// Cached revision metadata for a season poster.
#[derive(Debug, Clone, Serialize)]
pub struct SeasonPosterRev {
    pub poster_rev: String,
    pub updated_at: DateTime<Utc>,
}

/// Binary artwork payload ready to stream from HTTP `GET` handlers with ETag headers.
#[derive(Debug, Clone)]
pub struct ServedArtwork {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    pub etag: String,
    pub content_hash: String,
    pub updated_at: DateTime<Utc>,
}

/// Aggregate disk & DB statistics for the local artwork cache.
#[derive(Debug, Clone, Serialize)]
pub struct ArtworkCacheStats {
    pub enabled: bool,
    pub season_posters_enabled: bool,
    pub max_mb: u64,
    pub cached_items: u64,
    pub pending_items: u64,
    pub failed_items: u64,
    pub total_bytes: u64,
    pub cache_dir: String,
}

type InFlightPrefetchMap = HashMap<String, broadcast::Sender<Result<(), String>>>;

pub(super) struct ArtworkServiceInner {
    pub(super) db: DbPools,
    pub(super) config_store: ConfigStore,
    pub(super) settings: SettingsService,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) http_factory: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) media_cover_dir: PathBuf,
    pub(super) decode_semaphore: Arc<Semaphore>,
    pub(super) pending_notify: Arc<Notify>,
    pub(super) in_flight: Arc<Mutex<InFlightPrefetchMap>>,
    pub(super) active_slots: Arc<Mutex<HashSet<(PathBuf, ArtworkKind)>>>,
    pub(super) cache_epoch: Arc<AtomicU64>,
    pub(super) allow_local_fetch_for_tests: AtomicBool,
    pub(super) proxy_cache: Cache<String, Arc<ServedArtwork>>,
    pub(super) prefetch_tx: mpsc::Sender<PrefetchRequest>,
    pub(super) prefetch_rx: Arc<Mutex<Option<mpsc::Receiver<PrefetchRequest>>>>,
    pub(super) worker_started: Arc<AtomicBool>,
    pub(super) shutdown: Mutex<CancellationToken>,
}

enum LookupOutcome {
    Hit(ServedArtwork),
    BackoffActive,
    Miss,
}

/// Instance-owned local `media_cover/` cache coordinator.
/// Boxed behind `Arc` so cloning into `CatalogService`/`TargetService`/`AppRuntime` stays 8 bytes.
#[derive(Clone)]
pub struct ArtworkService {
    pub(super) inner: Arc<ArtworkServiceInner>,
}

impl ArtworkService {
    pub fn new(
        db: DbPools,
        config_store: ConfigStore,
        settings: SettingsService,
        secret_key: Arc<SecretKey>,
        http_factory: HttpClientFactory,
        http_resilience: HttpResilience,
        data_dir: PathBuf,
    ) -> Self {
        let (prefetch_tx, prefetch_rx) = mpsc::channel(PREFETCH_QUEUE_CAPACITY);
        let proxy_cache = Cache::builder()
            .weigher(|_k: &String, v: &Arc<ServedArtwork>| {
                u32::try_from(v.bytes.len()).unwrap_or(u32::MAX)
            })
            .max_capacity(PROXY_CACHE_MAX_BYTES)
            .time_to_live(PROXY_CACHE_TTL)
            .build();
        Self {
            inner: Arc::new(ArtworkServiceInner {
                db,
                config_store,
                settings,
                secret_key,
                http_factory,
                http_resilience,
                media_cover_dir: data_dir.join(storage::MEDIA_COVER_SUBDIR),
                decode_semaphore: Arc::new(Semaphore::new(DECODE_CONCURRENCY)),
                pending_notify: Arc::new(Notify::new()),
                in_flight: Arc::new(Mutex::new(HashMap::new())),
                active_slots: Arc::new(Mutex::new(HashSet::new())),
                cache_epoch: Arc::new(AtomicU64::new(0)),
                allow_local_fetch_for_tests: AtomicBool::new(false),
                proxy_cache,
                prefetch_tx,
                prefetch_rx: Arc::new(Mutex::new(Some(prefetch_rx))),
                worker_started: Arc::new(AtomicBool::new(false)),
                shutdown: Mutex::new(CancellationToken::new()),
            }),
        }
    }

    /// Opts into `ArtworkFetchPolicy::AllowLoopbackForTests` for local `wiremock` test harnesses.
    /// Production code must never enable this.
    pub fn set_allow_local_fetch_for_tests(&self, allow: bool) {
        self.inner
            .allow_local_fetch_for_tests
            .store(allow, Ordering::Release);
    }

    /// Returns the filesystem path to `<data_dir>/media_cover`.
    pub fn cache_dir(&self) -> &std::path::Path {
        &self.inner.media_cover_dir
    }

    /// Wakes the background artwork worker after a commit creates or updates `pending` rows.
    pub fn notify_pending(&self) {
        self.inner.pending_notify.notify_one();
    }

    /// Returns whether local artwork caching is enabled in `MetadataSettings`.
    pub async fn is_cache_enabled(&self) -> bool {
        self.inner
            .settings
            .get_metadata()
            .await
            .map(|m| m.settings.artwork_cache_enabled)
            .unwrap_or(true)
    }

    /// Returns whether local season poster caching is enabled in `MetadataSettings`.
    pub async fn is_season_posters_enabled(&self) -> bool {
        self.inner
            .settings
            .get_metadata()
            .await
            .map(|m| m.settings.artwork_cache_season_posters)
            .unwrap_or(true)
    }

    /// Best-effort removal of a deleted/merged media item's cached artwork directory.
    pub async fn remove_media_dir(&self, media_item_id: i64) {
        let root = self.inner.media_cover_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            storage::remove_media_dir_sync(&root, media_item_id);
        })
        .await;
    }

    /// Best-effort removal of a deleted collection's cached artwork directory.
    #[allow(dead_code)]
    pub async fn remove_collection_dir(&self, collection_id: i64) {
        let root = self.inner.media_cover_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            storage::remove_collection_dir_sync(&root, collection_id);
        })
        .await;
    }

    /// Strictly `ReadDb`-only lookup for a media item's cached artwork variant.
    /// On cache miss when enabled and not in retry backoff, triggers a single-flight prefetch and
    /// waits up to 4s for the worker to persist the file.
    pub async fn serve_media_artwork(
        &self,
        media_item_id: i64,
        kind: ArtworkKind,
        variant: ArtworkVariant,
    ) -> Result<Option<ServedArtwork>, CoreError> {
        let rel = storage::media_variant_rel(media_item_id, kind, variant);
        if let Some(cached) = self
            .lookup_media_artwork_row(media_item_id, kind)
            .await?
        {
            match self
                .resolve_row_or_backoff(cached, kind, variant, &rel, None)
                .await?
            {
                LookupOutcome::Hit(served) => return Ok(Some(served)),
                LookupOutcome::BackoffActive => return Ok(None),
                LookupOutcome::Miss => {}
            }
        }

        if !self.is_cache_enabled().await {
            return Ok(None);
        }
        let source_url = match kind {
            ArtworkKind::Poster | ArtworkKind::Fanart => {
                let Some(item) = media_items::Entity::find_by_id(media_item_id)
                    .one(self.inner.db.read().conn())
                    .await?
                else {
                    return Ok(None);
                };
                match kind {
                    ArtworkKind::Poster => item.poster_url,
                    ArtworkKind::Fanart => item.backdrop_url,
                    _ => None,
                }
            }
            ArtworkKind::Banner | ArtworkKind::Clearlogo => self
                .lookup_media_artwork_row(media_item_id, kind)
                .await?
                .map(|r| r.source_url),
        };
        let Some(url) = source_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };

        let key = format!("media:{media_item_id}:{}", kind.as_str());
        if self
            .await_single_flight_prefetch(key, ArtworkOwnerKey::Media(media_item_id), kind, url)
            .await
            && let Some(row) = self.lookup_media_artwork_row(media_item_id, kind).await?
            && let LookupOutcome::Hit(served) = self
                .resolve_row_or_backoff(row, kind, variant, &rel, None)
                .await?
        {
            return Ok(Some(served));
        }
        Ok(None)
    }

    /// Strictly `ReadDb`-only lookup for a season poster variant with single-flight miss prefetch.
    pub async fn serve_season_poster(
        &self,
        media_item_id: i64,
        season_number: i32,
        variant: ArtworkVariant,
    ) -> Result<Option<ServedArtwork>, CoreError> {
        let season = seasons::Entity::find()
            .filter(seasons::Column::MediaItemId.eq(media_item_id))
            .filter(seasons::Column::SeasonNumber.eq(season_number))
            .one(self.inner.db.read().conn())
            .await?;
        let Some(season) = season else {
            return Ok(None);
        };
        let rel = storage::season_variant_rel(media_item_id, season_number, variant);
        let source_url_opt = season
            .poster_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(row) = self.lookup_season_artwork_row(season.id).await? {
            match self
                .resolve_row_or_backoff(row, ArtworkKind::Poster, variant, &rel, source_url_opt)
                .await?
            {
                LookupOutcome::Hit(served) => return Ok(Some(served)),
                LookupOutcome::BackoffActive => return Ok(None),
                LookupOutcome::Miss => {}
            }
        }

        let meta = self.inner.settings.get_metadata().await?;
        if !meta.settings.artwork_cache_enabled || !meta.settings.artwork_cache_season_posters {
            return Ok(None);
        }
        let Some(url) = source_url_opt.map(ToString::to_string) else {
            return Ok(None);
        };

        let key = format!("season:{media_item_id}:{season_number}");
        if self
            .await_single_flight_prefetch(
                key,
                ArtworkOwnerKey::Season {
                    media_item_id,
                    season_id: season.id,
                    season_number,
                },
                ArtworkKind::Poster,
                url,
            )
            .await
            && let Some(row) = self.lookup_season_artwork_row(season.id).await?
            && let LookupOutcome::Hit(served) = self
                .resolve_row_or_backoff(row, ArtworkKind::Poster, variant, &rel, None)
                .await?
        {
            return Ok(Some(served));
        }
        Ok(None)
    }

    /// Strictly `ReadDb`-only lookup for a collection cover variant with single-flight miss prefetch.
    pub async fn serve_collection_artwork(
        &self,
        collection_id: i64,
        kind: ArtworkKind,
        variant: ArtworkVariant,
    ) -> Result<Option<ServedArtwork>, CoreError> {
        if !kind.is_collection_supported() {
            return Ok(None);
        }
        let rel = storage::collection_variant_rel(collection_id, kind, variant);
        if let Some(row) = self
            .lookup_collection_artwork_row(collection_id, kind)
            .await?
        {
            match self
                .resolve_row_or_backoff(row, kind, variant, &rel, None)
                .await?
            {
                LookupOutcome::Hit(served) => return Ok(Some(served)),
                LookupOutcome::BackoffActive => return Ok(None),
                LookupOutcome::Miss => {}
            }
        }

        if !self.is_cache_enabled().await {
            return Ok(None);
        }
        let col = collections::Entity::find_by_id(collection_id)
            .one(self.inner.db.read().conn())
            .await?;
        let Some(col) = col else {
            return Ok(None);
        };
        let source_url = match kind {
            ArtworkKind::Poster => col.poster_url,
            ArtworkKind::Fanart => col.backdrop_url,
            _ => None,
        };
        let Some(url) = source_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };

        let key = format!("collection:{collection_id}:{}", kind.as_str());
        if self
            .await_single_flight_prefetch(
                key,
                ArtworkOwnerKey::Collection(collection_id),
                kind,
                url,
            )
            .await
            && let Some(row) = self
                .lookup_collection_artwork_row(collection_id, kind)
                .await?
            && let LookupOutcome::Hit(served) = self
                .resolve_row_or_backoff(row, kind, variant, &rel, None)
                .await?
        {
            return Ok(Some(served));
        }
        Ok(None)
    }

    async fn lookup_media_artwork_row(
        &self,
        media_item_id: i64,
        kind: ArtworkKind,
    ) -> Result<Option<media_artwork::Model>, CoreError> {
        media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.eq(media_item_id))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .one(self.inner.db.read().conn())
            .await
            .map_err(CoreError::from)
    }

    async fn lookup_season_artwork_row(
        &self,
        season_id: i64,
    ) -> Result<Option<media_artwork::Model>, CoreError> {
        media_artwork::Entity::find()
            .filter(media_artwork::Column::SeasonId.eq(season_id))
            .filter(media_artwork::Column::Kind.eq(ArtworkKind::Poster.as_str()))
            .one(self.inner.db.read().conn())
            .await
            .map_err(CoreError::from)
    }

    async fn lookup_collection_artwork_row(
        &self,
        collection_id: i64,
        kind: ArtworkKind,
    ) -> Result<Option<media_artwork::Model>, CoreError> {
        media_artwork::Entity::find()
            .filter(media_artwork::Column::CollectionId.eq(collection_id))
            .filter(media_artwork::Column::Kind.eq(kind.as_str()))
            .one(self.inner.db.read().conn())
            .await
            .map_err(CoreError::from)
    }

    async fn resolve_row_or_backoff(
        &self,
        row: media_artwork::Model,
        kind: ArtworkKind,
        variant: ArtworkVariant,
        rel: &std::path::Path,
        expected_source_url: Option<&str>,
    ) -> Result<LookupOutcome, CoreError> {
        if row.state == "failed" {
            let same_url = expected_source_url
                .is_none_or(|u| slots::sha256_hex(u) == row.source_url_hash);
            if same_url
                && row
                    .next_retry_at
                    .is_some_and(|next| next.with_timezone(&Utc) > Utc::now())
            {
                return Ok(LookupOutcome::BackoffActive);
            }
            return Ok(LookupOutcome::Miss);
        }
        if row.state != "cached" {
            return Ok(LookupOutcome::Miss);
        }
        let Some(content_hash) = row.content_hash.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(LookupOutcome::Miss);
        };
        let root = self.inner.media_cover_dir.clone();
        let rel_owned = rel.to_path_buf();
        let Some(bytes) = tokio::task::spawn_blocking(move || {
            storage::read_variant_bytes(&root, &rel_owned)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork read panicked: {e}")))??
        else {
            return Ok(LookupOutcome::Miss);
        };
        let content_type = row
            .format
            .as_deref()
            .and_then(|s| s.parse::<ArtworkFormat>().ok())
            .unwrap_or_else(|| kind.default_format())
            .content_type();
        let rev = short_revision_from_hash(content_hash);
        let etag = format!("\"{rev}-{}\"", variant.as_str());
        Ok(LookupOutcome::Hit(ServedArtwork {
            bytes,
            content_type,
            etag,
            content_hash: rev,
            updated_at: row.cached_at.unwrap_or(row.updated_at).with_timezone(&Utc),
        }))
    }

    async fn await_single_flight_prefetch(
        &self,
        key: String,
        owner: ArtworkOwnerKey,
        kind: ArtworkKind,
        source_url: String,
    ) -> bool {
        if !self.inner.worker_started.load(Ordering::Acquire) || self.inner.prefetch_tx.is_closed()
        {
            return false;
        }
        let (mut rx, should_enqueue) = {
            let mut map = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&key) {
                (existing.subscribe(), false)
            } else {
                let (tx, rx) = broadcast::channel(1);
                map.insert(key.clone(), tx);
                (rx, true)
            }
        };

        if should_enqueue {
            let guard = InFlightGuard::new(self.inner.in_flight.clone(), key);
            if self
                .inner
                .prefetch_tx
                .try_send(PrefetchRequest {
                    owner,
                    kind,
                    source_url,
                    guard,
                })
                .is_err()
            {
                return false;
            }
        }

        matches!(
            tokio::time::timeout(PREFETCH_WAIT_TIMEOUT, rx.recv()).await,
            Ok(Ok(Ok(())))
        )
    }

    /// Returns aggregate read-only statistics for the local artwork cache via SQL `GROUP BY`.
    pub async fn stats(&self) -> Result<ArtworkCacheStats, CoreError> {
        use sea_orm::ExprTrait;
        let meta = self.inner.settings.get_metadata().await?;
        let rows: Vec<(String, i64, Option<i64>)> = media_artwork::Entity::find()
            .select_only()
            .column(media_artwork::Column::State)
            .expr_as(
                Expr::col(media_artwork::Column::Id).count(),
                "cnt",
            )
            .expr_as(
                Expr::expr(Func::coalesce([
                    Expr::col(media_artwork::Column::ByteSize).sum(),
                    Expr::value(0i64),
                ]))
                .cast_as(Alias::new("BIGINT")),
                "bytes",
            )
            .group_by(media_artwork::Column::State)
            .into_tuple()
            .all(self.inner.db.read().conn())
            .await?;

        let mut cached_items = 0u64;
        let mut pending_items = 0u64;
        let mut failed_items = 0u64;
        let mut total_bytes = 0u64;
        for (state, count, bytes) in rows {
            let count_u64 = std::cmp::Ord::max(count, 0) as u64;
            match state.as_str() {
                "cached" => {
                    cached_items = count_u64;
                    total_bytes = std::cmp::Ord::max(bytes.unwrap_or(0), 0) as u64;
                }
                "pending" => pending_items = count_u64,
                "failed" => failed_items = count_u64,
                _ => {}
            }
        }
        Ok(ArtworkCacheStats {
            enabled: meta.settings.artwork_cache_enabled,
            season_posters_enabled: meta.settings.artwork_cache_season_posters,
            max_mb: meta.settings.artwork_cache_max_mb,
            cached_items,
            pending_items,
            failed_items,
            total_bytes,
            cache_dir: self.inner.media_cover_dir.to_string_lossy().to_string(),
        })
    }

    /// Clears all cached files under `media_cover/`, invalidates `proxy_cache`, bumps
    /// `cache_epoch` both before and after disk removal to discard in-flight writes, resets
    /// `media_artwork` rows to `pending` in ascending-ID chunks, and notifies the worker if enabled.
    pub async fn clear_cache(&self) -> Result<u64, CoreError> {
        use marquee_db::PgLockExt;

        self.inner.cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.inner.proxy_cache.invalidate_all();

        let root = self.inner.media_cover_dir.clone();
        tokio::task::spawn_blocking(move || storage::clear_all_cache_files(&root))
            .await
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork clear panicked: {e}")))??;

        // Second epoch bump after clearing disk closes the window for workers that captured
        // the first bumped epoch right before `rename` removed `media/`.
        self.inner.cache_epoch.fetch_add(1, Ordering::AcqRel);

        let now = Utc::now().fixed_offset();
        let mut last_id = 0i64;
        let mut cleared_rows = 0u64;
        loop {
            let chunk_ids: Vec<i64> = media_artwork::Entity::find()
                .select_only()
                .column(media_artwork::Column::Id)
                .filter(media_artwork::Column::Id.gt(last_id))
                .order_by_asc(media_artwork::Column::Id)
                .limit(500)
                .into_tuple::<i64>()
                .all(self.inner.db.read().conn())
                .await?;
            if chunk_ids.is_empty() {
                break;
            }
            last_id = *chunk_ids.last().unwrap();
            let chunk_len = chunk_ids.len();
            let updated = self
                .inner
                .db
                .write_tx_retry(|tx| {
                    let chunk_ids = chunk_ids.clone();
                    Box::pin(async move {
                        let locked_ids: Vec<i64> = media_artwork::Entity::find()
                            .select_only()
                            .column(media_artwork::Column::Id)
                            .filter(media_artwork::Column::Id.is_in(chunk_ids))
                            .order_by_asc(media_artwork::Column::Id)
                            .lock_exclusive_pg(tx)
                            .into_tuple::<i64>()
                            .all(tx)
                            .await?;
                        if locked_ids.is_empty() {
                            return Ok::<u64, CoreError>(0);
                        }
                        let res = media_artwork::Entity::update_many()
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
                                media_artwork::Column::FailureCount,
                                sea_orm::sea_query::Expr::value(0i32),
                            )
                            .col_expr(
                                media_artwork::Column::LastError,
                                sea_orm::sea_query::Expr::value(Option::<String>::None),
                            )
                            .col_expr(
                                media_artwork::Column::NextRetryAt,
                                sea_orm::sea_query::Expr::value(
                                    Option::<DateTime<chrono::FixedOffset>>::None,
                                ),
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
                            .filter(media_artwork::Column::Id.is_in(locked_ids))
                            .exec(tx)
                            .await?;
                        Ok::<u64, CoreError>(res.rows_affected)
                    })
                })
                .await?;
            cleared_rows += updated;
            if chunk_len < 500 {
                break;
            }
        }

        if self.is_cache_enabled().await {
            self.notify_pending();
        }
        Ok(cleared_rows)
    }

    /// Removes orphaned directories under `media_cover/{media,collections}/` whose owners no longer
    /// exist in the database (invoked by daily `HousekeepingPruningJobHandler`).
    pub async fn prune_orphans(&self, cancel: &CancellationToken) -> Result<u64, CoreError> {
        if cancel.is_cancelled() {
            return Ok(0);
        }
        let snapshot_started_at = SystemTime::now();
        let conn = self.inner.db.read().conn();
        let valid_media: HashSet<i64> = media_items::Entity::find()
            .select_only()
            .column(media_items::Column::Id)
            .into_tuple::<i64>()
            .all(conn)
            .await?
            .into_iter()
            .collect();
        let valid_collections: HashSet<i64> = collections::Entity::find()
            .select_only()
            .column(collections::Column::Id)
            .into_tuple::<i64>()
            .all(conn)
            .await?
            .into_iter()
            .collect();
        if cancel.is_cancelled() {
            return Ok(0);
        }
        let root = self.inner.media_cover_dir.clone();
        let pruned = tokio::task::spawn_blocking(move || {
            storage::prune_orphan_dirs(&root, &valid_media, &valid_collections, snapshot_started_at)
        })
        .await
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Artwork prune panicked: {e}")))?;
        Ok(pruned)
    }
}
