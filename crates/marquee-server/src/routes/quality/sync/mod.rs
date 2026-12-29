//! Quality sync route composition (`/quality/sync-*`, `/quality/bad-groups*`, `/quality/catalog*`, `/quality/import`).
//!
//! Merges `sources`, `catalog`, and `bad_groups` OpenAPI routers and re-exports their public DTOs.
//! Does *not* own upstream HTTP fetching or bundle application (`marquee-core::quality::sync`).
//! Invariants: all endpoints require pre-path/pre-body `RequireSystemSettings`, reject non-object
//! JSON payloads, and enforce ops/interactive rate limits plus audit logging on mutations.

use std::sync::Arc;

use utoipa_axum::router::OpenApiRouter;

use crate::middleware::ServerState;

mod bad_groups;
mod catalog;
mod sources;

pub use self::bad_groups::UpdateBadGroupsFeedBody;
pub use self::catalog::{
    CatalogImportBody, CatalogImportResponse, CatalogProfileEntryResponse, CatalogQueryBody,
    DirectImportBody,
};
pub use self::sources::{
    ProfileSyncSourceResponse, QualitySyncSettingsResponse, SaveProfileSyncSourceBody,
    UpdateQualitySyncSettingsBody,
};

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(sources::router())
        .merge(catalog::router())
        .merge(bad_groups::router())
}
