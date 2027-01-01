//! Media acquisition subsystem (`AcquisitionService`): indexers, download clients, search, grab, and CDH.
//!
//! Owns `AcquisitionService`, per-table ChaCha20-Poly1305 AAD builders, instance-scoped moka caches,
//! SeaDex lookup, and submodule wiring for `clients`, `indexers`, `prowlarr`, `search`, `grab`, `cdh`, and `history`.
//! Does *not* own HTTP adapters (`marquee-integrations`) or file imports (`importer/`).
//! Invariants: zero global mutable state (caches live on `AcquisitionService`); all secrets encrypted with table/row AAD.

pub mod cdh;
mod clients;
pub mod grab;
pub(crate) mod history;
mod indexers;
pub mod orphans;
mod prowlarr;
pub mod search;
mod types;
mod validation;

pub use cdh::{
    CdhCycleSummary, CdhFallbackSearchSpec, DownloadedPathScanRequest,
    JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_MISSING_UPGRADE_SWEEP, JOB_PROCESS_DELAYED_GRABS,
    JOB_PROWLARR_SYNC, JOB_RSS_SYNC, JOB_TARGET_SEARCH, ProwlarrSyncJobHandler, QueueEntryView,
    TargetSearchJobHandler,
};
pub use grab::{
    DelayedProcessSummary, GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView,
    TrackedDownloadView,
};
pub use search::{
    AutoSearchOutcome, EvaluatedReleaseView, IndexerSearchTelemetry, PushReleaseOutcome,
    PushReleaseRequest, RssSyncSummary, SweepMode, SweepScope, SweepSummary, TargetSearchResult,
};
pub use orphans::{
    JOB_ORPHAN_DOWNLOADS_AUDIT, OrphanDeleteFailure, OrphanDeleteOutcome,
    OrphanDownloadsAuditJobHandler, OrphanEntryKind, OrphanEntryView, OrphanReportCache,
    OrphanReportSnapshot, OrphanScanReport, OrphanScanRootCandidate,
};
pub use prowlarr::check_prowlarr_secret_origin_binding;
pub use types::{
    ActivityHistoryFilter, ActivityHistorySortKey, ActivityHistoryView, AddBlocklistInput,
    BlocklistEntryView, BlocklistFilter, BlocklistSortKey, DownloadClientView, IndexerView,
    MarkFailedResult, ProwlarrConfigView, ProwlarrSyncSummary, ProwlarrTestResult,
    QueueStatusView, RemotePathMappingView, SaveDownloadClientInput, SaveIndexerInput,
    SaveProwlarrConfigInput, SaveRemotePathMappingInput,
};

pub(crate) use validation::{
    SQL_IN_CHUNK_SIZE, classify_indexer_error, clean_opt, validate_required_name,
};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use marquee_db::entities::{anime_id_mappings, media_external_ids, media_items};
use marquee_db::DbPools;
use marquee_domain::{DownloadProtocol, EpisodeId, IndexerId, MediaType, VersionTargetId};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::indexers::IndexerCapabilities;
use marquee_integrations::quality_sync::{
    DEFAULT_SEADEX_BASE_URL, SeaDexClient, SeaDexEntry,
};
use marquee_integrations::resilience::HttpResilience;
use moka::Expiry;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use secrecy::{ExposeSecret, SecretString};

use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::events::EventBus;
use crate::importer::ImportService;
use crate::quality::QualityService;

pub(crate) fn aad_download_client(id: i64) -> Vec<u8> {
    format!("download_clients:secret_enc:{id}").into_bytes()
}

pub(crate) fn aad_indexer(id: i64) -> Vec<u8> {
    format!("indexers:api_key_enc:{id}").into_bytes()
}

pub(crate) fn aad_indexer_additional_params(id: i64) -> Vec<u8> {
    format!("indexers:additional_params:{id}").into_bytes()
}

pub(crate) fn aad_indexer_base_url(id: i64) -> Vec<u8> {
    format!("indexers:base_url:{id}").into_bytes()
}

pub(crate) fn aad_pending_grab(id: i64) -> Vec<u8> {
    format!("pending_delayed_grabs:download_url_enc:{id}").into_bytes()
}

struct IndexerCapsExpiry;

impl Expiry<(i64, i64), Option<IndexerCapabilities>> for IndexerCapsExpiry {
    fn expire_after_create(
        &self,
        _key: &(i64, i64),
        value: &Option<IndexerCapabilities>,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(if value.is_some() {
            Duration::from_secs(6 * 60 * 60)
        } else {
            Duration::from_secs(5 * 60)
        })
    }
}

/// Snapshot of an evaluated indexer search result stored in the instance-owned GUID cache so
/// standard Arr `POST /release { guid, indexerId }` grabs succeed without requiring a second live
/// indexer search or `movieId`/`seriesId` fields.
#[derive(Debug, Clone)]
pub struct CachedSearchRelease {
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub is_movie: bool,
    pub title: String,
    pub download_url_redacted: String,
    pub protocol: DownloadProtocol,
    pub indexer_id: IndexerId,
    pub indexer_name: String,
    pub quality: String,
    pub custom_format_score: i32,
    pub size_bytes: Option<i64>,
    pub published_at: Option<DateTime<Utc>>,
    pub info_hash: Option<String>,
    pub is_season_pack: bool,
}

#[derive(Clone)]
pub struct AcquisitionService {
    pub(crate) db: DbPools,
    pub(crate) secret_key: Arc<SecretKey>,
    pub(crate) config_store: ConfigStore,
    pub(crate) quality: QualityService,
    pub(crate) importer: ImportService,
    pub(crate) events: EventBus,
    pub(crate) http_factory: HttpClientFactory,
    pub(crate) http_resilience: HttpResilience,
    pub(crate) seadex: SeaDexClient,
    pub(crate) grab_url_cache: moka::future::Cache<String, SecretString>,
    pub(crate) release_guid_cache: moka::future::Cache<String, CachedSearchRelease>,
    pub(crate) indexer_caps_cache: moka::future::Cache<(i64, i64), Option<IndexerCapabilities>>,
    pub(crate) orphan_report_cache: OrphanReportCache,
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) mobile_push: Option<crate::mobile_push::MobilePushService>,
}

impl AcquisitionService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        config_store: ConfigStore,
        quality: QualityService,
        importer: ImportService,
        events: EventBus,
        http_factory: HttpClientFactory,
        http_resilience: HttpResilience,
    ) -> Self {
        let grab_url_cache = moka::future::Cache::builder()
            .max_capacity(20_000)
            .time_to_live(Duration::from_secs(30 * 60))
            .build();
        let release_guid_cache = moka::future::Cache::builder()
            .max_capacity(2_000)
            .time_to_live(Duration::from_secs(30 * 60))
            .build();
        let indexer_caps_cache = moka::future::Cache::builder()
            .max_capacity(500)
            .expire_after(IndexerCapsExpiry)
            .build();
        let seadex = SeaDexClient::new(http_factory.clone(), DEFAULT_SEADEX_BASE_URL)
            .expect("default SeaDex base URL is valid")
            .with_resilience(http_resilience.clone());
        Self {
            db,
            secret_key,
            config_store,
            quality,
            importer,
            events,
            http_factory,
            http_resilience,
            seadex,
            grab_url_cache,
            release_guid_cache,
            indexer_caps_cache,
            orphan_report_cache: Arc::new(tokio::sync::RwLock::new(None)),
            data_dir: None,
            mobile_push: None,
        }
    }

    pub fn with_mobile_push(
        mut self,
        mobile_push: crate::mobile_push::MobilePushService,
    ) -> Self {
        self.mobile_push = Some(mobile_push);
        self
    }

    pub fn orphan_report_cache(&self) -> OrphanReportCache {
        Arc::clone(&self.orphan_report_cache)
    }

    pub fn with_seadex_client(mut self, seadex: SeaDexClient) -> Self {
        self.seadex = seadex;
        self
    }

    /// Checks whether a tracked download row exists (read-only helper for HTTP handlers).
    pub async fn tracked_download_exists(
        &self,
        id: marquee_domain::TrackedDownloadId,
    ) -> Result<bool, crate::error::CoreError> {
        let found = marquee_db::entities::tracked_downloads::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?;
        Ok(found.is_some())
    }

    /// Resolves whether `item` is anime content (`media_type == "anime"`, `anilist` external ID,
    /// or `anime_id_mappings` match) and, when `fetch_seadex` is `true`, performs a best-effort
    /// SeaDex lookup. Never fails searches or grabs if SeaDex is unreachable.
    pub(crate) async fn resolve_anime_and_seadex_for_item(
        &self,
        item: &media_items::Model,
        ext_ids: Option<&[media_external_ids::Model]>,
        fetch_seadex: bool,
    ) -> (bool, Option<SeaDexEntry>) {
        if item.media_type != MediaType::Anime.as_str()
            && item.media_type != MediaType::Movie.as_str()
            && item.media_type != MediaType::Series.as_str()
        {
            return (false, None);
        }
        let conn = self.db.read().conn();
        let owned_ext;
        let rows: &[media_external_ids::Model] = match ext_ids {
            Some(r) => r,
            None => {
                owned_ext = media_external_ids::Entity::find()
                    .filter(media_external_ids::Column::MediaItemId.eq(item.id))
                    .all(conn)
                    .await
                    .unwrap_or_default();
                &owned_ext
            }
        };

        let mut anilist_id = rows
            .iter()
            .find(|r| r.provider.eq_ignore_ascii_case("anilist"))
            .and_then(|r| r.external_id.trim().parse::<i32>().ok())
            .filter(|&id| id > 0);

        if anilist_id.is_none() {
            let tvdb_id = rows
                .iter()
                .find(|r| r.provider.eq_ignore_ascii_case("tvdb"))
                .and_then(|r| r.external_id.trim().parse::<i32>().ok());
            let tmdb_id = rows
                .iter()
                .find(|r| {
                    r.provider.eq_ignore_ascii_case("tmdb_tv")
                        || r.provider.eq_ignore_ascii_case("tmdb_movie")
                })
                .and_then(|r| r.external_id.trim().parse::<i32>().ok());
            let is_movie = item.media_type == MediaType::Movie.as_str();
            let media_type_filter = if is_movie {
                anime_id_mappings::Column::MediaType.eq("movie")
            } else {
                anime_id_mappings::Column::MediaType.ne("movie")
            };
            if let Some(tvdb) = tvdb_id {
                anilist_id = anime_id_mappings::Entity::find()
                    .filter(anime_id_mappings::Column::TvdbId.eq(tvdb))
                    .filter(media_type_filter.clone())
                    .one(conn)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|m| m.anilist_id)
                    .filter(|&id| id > 0);
            }
            if anilist_id.is_none()
                && let Some(tmdb) = tmdb_id
            {
                anilist_id = anime_id_mappings::Entity::find()
                    .filter(anime_id_mappings::Column::TmdbId.eq(tmdb))
                    .filter(media_type_filter)
                    .one(conn)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|m| m.anilist_id)
                    .filter(|&id| id > 0);
            }
        }

        let is_mapped_anime =
            item.media_type == MediaType::Anime.as_str() || anilist_id.is_some();
        let Some(al_id) = anilist_id.filter(|_| fetch_seadex) else {
            return (is_mapped_anime, None);
        };
        let entry = match self.seadex.fetch_entry(al_id).await {
            Ok(entry) => entry,
            Err(err) => {
                tracing::debug!(
                    media_item_id = item.id,
                    anilist_id = al_id,
                    error = %err,
                    "SeaDex lookup failed; continuing without SeaDex bonus"
                );
                None
            }
        };
        (true, entry)
    }

    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    /// Cache the unredacted download URL returned by an indexer search so interactive grabs
    /// can submit the redacted URL from the browser without ever exposing indexer API keys/passkeys.
    pub(crate) async fn remember_grab_url(
        &self,
        indexer_id: i64,
        redacted_url: &str,
        real_url: &str,
    ) {
        let redacted = redacted_url.trim();
        let real = real_url.trim();
        if redacted.is_empty() || real.is_empty() || redacted == real {
            return;
        }
        let real_secret = SecretString::from(real.to_string());
        self.grab_url_cache
            .insert(format!("{indexer_id}:{redacted}"), real_secret.clone())
            .await;
        self.grab_url_cache
            .insert(redacted.to_string(), real_secret)
            .await;
    }

    /// Caches evaluated search results by GUID (and `indexer_id:guid`) in the instance-owned
    /// `release_guid_cache` so standard Arr `{ guid, indexerId }` grabs work immediately.
    pub async fn remember_search_releases(
        &self,
        target_id: VersionTargetId,
        is_movie: bool,
        releases: &[EvaluatedReleaseView],
    ) {
        for r in releases {
            let guid = r.guid.trim();
            if guid.is_empty() {
                continue;
            }
            let entry = CachedSearchRelease {
                version_target_id: target_id,
                episode_ids: r.matched_episode_ids.clone(),
                is_movie,
                title: r.title.clone(),
                download_url_redacted: r.download_url_redacted.clone(),
                protocol: r.protocol,
                indexer_id: r.indexer_id,
                indexer_name: r.indexer_name.clone(),
                quality: r.quality.clone(),
                custom_format_score: r.custom_format_score,
                size_bytes: r.size_bytes.and_then(|s| i64::try_from(s).ok()),
                published_at: r.published_at,
                info_hash: r.info_hash.clone(),
                is_season_pack: r.is_season_pack,
            };
            self.release_guid_cache
                .insert(format!("{}:{guid}", r.indexer_id.as_i64()), entry.clone())
                .await;
            self.release_guid_cache
                .insert(guid.to_string(), entry)
                .await;
        }
    }

    /// Looks up a previously searched release by GUID.
    ///
    /// When `indexer_id` is provided, only the exact `indexer_id:guid` cache entry is checked
    /// (never falling back to an unprefixed entry from another indexer).
    pub async fn lookup_cached_release_by_guid(
        &self,
        indexer_id: Option<IndexerId>,
        guid: &str,
    ) -> Option<CachedSearchRelease> {
        let trimmed = guid.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(iid) = indexer_id {
            return self
                .release_guid_cache
                .get(&format!("{}:{trimmed}", iid.as_i64()))
                .await;
        }
        self.release_guid_cache.get(trimmed).await
    }

    /// Resolve a grab request's `download_url`, swapping any cached redacted URL back to its
    /// unredacted upstream URL before sending it to the download client.
    pub(crate) async fn resolve_grab_url(
        &self,
        indexer_id: Option<IndexerId>,
        submitted_url: &str,
    ) -> Result<String, CoreError> {
        let trimmed = submitted_url.trim();
        if let Some(id) = indexer_id
            && let Some(real) = self
                .grab_url_cache
                .get(&format!("{}:{trimmed}", id.as_i64()))
                .await
        {
            return Ok(real.expose_secret().to_string());
        }
        if let Some(real) = self.grab_url_cache.get(trimmed).await {
            return Ok(real.expose_secret().to_string());
        }
        if trimmed.contains("=REDACTED") || trimmed.contains("/REDACTED") {
            return Err(CoreError::BadRequest(
                "Release download URL has expired or was redacted. Please re-run the search and try grabbing again."
                    .into(),
            ));
        }
        Ok(trimmed.to_string())
    }
}
