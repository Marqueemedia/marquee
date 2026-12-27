//! Quality engine route composition (`/quality/*`) and shared payload size bounds.
//!
//! Merges `definitions`, `profiles`, `custom_formats`, `release_profiles`, `delay_profiles`,
//! `sync` (`sources`, `catalog`, `bad_groups`), and `evaluation` OpenAPI routers.
//! Does *not* own scoring or persistence (`marquee-domain::quality`, `marquee-core::quality`).
//! Invariants: all handlers declare pre-path/pre-body RBAC extractors (`RequireLibraryView` /
//! `RequireSystemSettings`), reject non-object JSON bodies, and audit mutating actions.

use std::sync::Arc;

use utoipa_axum::router::OpenApiRouter;

use crate::error::ApiError;
use crate::middleware::ServerState;

mod custom_formats;
mod definitions;
mod delay_profiles;
mod evaluation;
mod profiles;
mod release_profiles;
mod sync;

pub use custom_formats::{CustomFormatResponse, SaveCustomFormatBody};
pub use definitions::{
    ApplySizePresetBody, QualityDefinitionResponse, UpdateQualityDefinitionBody,
};
pub use delay_profiles::{DelayProfileResponse, PreferredProtocolDto, SaveDelayProfileBody};
pub use evaluation::{
    DraftProfileBody, EvaluateReleaseBody, SimulateProfileBody, SimulationResponse,
};
pub use profiles::{CloneAdvancedBody, QualityProfileResponse, SaveQualityProfileBody};
pub use release_profiles::{ReleaseProfileResponse, SaveReleaseProfileBody};
pub use sync::{
    CatalogImportBody, CatalogImportResponse, CatalogProfileEntryResponse, CatalogQueryBody,
    DirectImportBody, ProfileSyncSourceResponse, QualitySyncSettingsResponse,
    SaveProfileSyncSourceBody, UpdateBadGroupsFeedBody, UpdateQualitySyncSettingsBody,
};

pub(super) const MAX_QUALITIES: usize = 64;
pub(super) const MAX_FORMAT_SCORES: usize = 500;
pub(super) const MAX_CONDITIONS: usize = 64;
pub(super) const MAX_TAG_IDS: usize = 128;
pub(super) const MAX_RELEASE_TERMS: usize = 128;
pub(super) const MAX_SELECTED_URLS: usize = 200;
pub(super) const MAX_RELEASE_TITLE_LEN: usize = 1024;
pub(super) const MAX_INDEXER_FLAGS: usize = 64;

pub(super) fn default_true() -> bool {
    true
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
        .merge(definitions::router())
        .merge(profiles::router())
        .merge(custom_formats::router())
        .merge(release_profiles::router())
        .merge(delay_profiles::router())
        .merge(sync::router())
        .merge(evaluation::router())
}
