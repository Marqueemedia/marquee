//! Acquisition route composition (`/indexers/*`, `/downloads/*`) and shared validation helpers.
//!
//! Merges `indexers`, `prowlarr`, `clients`, `queue`, and `history` OpenAPI routers and defines
//! shared payload size bounds. Delegates all acquisition logic to `marquee-core::acquisition`.

use std::sync::Arc;

use utoipa_axum::router::OpenApiRouter;

use crate::error::ApiError;
use crate::middleware::ServerState;

mod clients;
mod history;
mod indexers;
mod orphans;
mod prowlarr;
mod queue;

pub use clients::{
    DownloadClientResponse, RemotePathMappingResponse, SaveDownloadClientBody,
    SaveRemotePathMappingBody, TestDownloadClientConfigBody,
};
pub use history::{
    ActivityHistoryResponse, AddBlocklistBody, BlocklistEntryResponse, BlocklistQueryParams,
    DeletedCountResponse, HistoryQueryParams,
};
pub use indexers::{
    EvaluatedReleaseResponse, IndexerResponse, IndexerSearchTelemetryResponse, SaveIndexerBody,
    SearchTargetBody, TargetSearchResponse, TestIndexerConfigBody,
};
pub use prowlarr::{
    ProwlarrActionBody, ProwlarrConfigResponse, ProwlarrTestResponse, SaveProwlarrConfigBody,
};
pub use queue::{
    DelayedQueryParams, GrabOutcomeResponse, GrabReleaseBody, ManualImportBody,
    PendingDelayedGrabResponse, QueueEntryResponse, RemoveQueueQuery, TrackedDownloadResponse,
};

pub(super) const MAX_CATEGORIES: usize = 500;
pub(super) const MAX_TAG_IDS: usize = 128;
pub(super) const MAX_EPISODE_IDS: usize = 500;
pub(super) const MAX_EXTERNAL_ID_LEN: usize = 256;
pub(super) const MAX_QUERY_OVERRIDE_LEN: usize = 512;
pub(super) const MAX_DOWNLOAD_URL_LEN: usize = 8_192;
pub(super) const MAX_FILE_PATH_LEN: usize = 4_096;
pub(super) const MAX_DOWNLOAD_ID_LEN: usize = 256;

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn validate_page_bounds(page: Option<u64>, page_size: Option<u64>) -> Result<(), ApiError> {
    if page.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation(
            "page",
            "page exceeds maximum allowed int64 value",
        ));
    }
    if page_size.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation(
            "page_size",
            "page_size exceeds maximum allowed int64 value",
        ));
    }
    Ok(())
}

pub(super) fn validate_vec_bound(field: &str, len: usize, max: usize) -> Result<(), ApiError> {
    if len > max {
        return Err(ApiError::validation(
            field,
            format!("{field} must contain at most {max} entries"),
        ));
    }
    Ok(())
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(indexers::router())
        .merge(prowlarr::router())
        .merge(clients::router())
        .merge(orphans::router())
        .merge(queue::router())
        .merge(history::router())
}
