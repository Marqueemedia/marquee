pub mod cdh;
mod clients;
pub mod grab;
mod history;
mod indexers;
mod prowlarr;
pub mod search;
mod types;
mod validation;

pub use cdh::{
    CdhCycleSummary, JOB_COMPLETED_DOWNLOAD_HANDLING, JOB_MISSING_UPGRADE_SWEEP,
    JOB_PROCESS_DELAYED_GRABS, JOB_PROWLARR_SYNC, JOB_RSS_SYNC, JOB_TARGET_SEARCH,
    ProwlarrSyncJobHandler, QueueEntryView, TargetSearchJobHandler,
};
pub use grab::{
    DelayedProcessSummary, GrabOutcome, GrabReleaseRequest, PendingDelayedGrabView,
    TrackedDownloadView,
};
pub use search::{
    AutoSearchOutcome, EvaluatedReleaseView, IndexerSearchTelemetry, RssSyncSummary, SweepSummary,
    TargetSearchResult,
};
pub use types::{
    ActivityHistoryFilter, ActivityHistoryView, AddBlocklistInput, BlocklistEntryView,
    DownloadClientView, IndexerView, MarkFailedResult, ProwlarrConfigView, ProwlarrSyncSummary,
    ProwlarrTestResult, QueueStatusView, RemotePathMappingView, SaveDownloadClientInput,
    SaveIndexerInput, SaveProwlarrConfigInput, SaveRemotePathMappingInput,
};

pub(crate) use validation::{
    SQL_IN_CHUNK_SIZE, classify_indexer_error, clean_opt, validate_required_name,
};

use std::path::PathBuf;
use std::sync::Arc;

use marquee_db::DbPools;
use marquee_domain::IndexerId;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::indexers::IndexerCapabilities;
use marquee_integrations::resilience::HttpResilience;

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
    pub(crate) grab_url_cache: moka::future::Cache<String, String>,
    pub(crate) indexer_caps_cache: moka::future::Cache<i64, IndexerCapabilities>,
    pub(crate) data_dir: Option<PathBuf>,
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
            .max_capacity(10_000)
            .time_to_live(std::time::Duration::from_secs(30 * 60))
            .build();
        let indexer_caps_cache = moka::future::Cache::builder()
            .max_capacity(500)
            .time_to_live(std::time::Duration::from_secs(6 * 60 * 60))
            .build();
        Self {
            db,
            secret_key,
            config_store,
            quality,
            importer,
            events,
            http_factory,
            http_resilience,
            grab_url_cache,
            indexer_caps_cache,
            data_dir: None,
        }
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
        self.grab_url_cache
            .insert(format!("{indexer_id}:{redacted}"), real.to_string())
            .await;
        self.grab_url_cache
            .insert(redacted.to_string(), real.to_string())
            .await;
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
            return Ok(real);
        }
        if let Some(real) = self.grab_url_cache.get(trimmed).await {
            return Ok(real);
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
