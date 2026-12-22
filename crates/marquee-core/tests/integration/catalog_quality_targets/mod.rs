//! Integration test suite for `CatalogService`, `QualityService`, and `TargetService`.
//!
//! Shared runtime setup lives here; tests are grouped into `quality_and_targets`,
//! `catalog_and_metadata`, and `rematch_and_lifecycle`.

mod quality_and_targets;
mod catalog_and_metadata;
mod rematch_and_lifecycle;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use marquee_core::{
    AddImportExclusionInput, AnimeMappingQuery, AppRuntime, BulkUpdateTargetsInput, CoreError,
    CreateLibraryInput, CreateVersionTargetInput, MediaCatalogFilter, PreferredProtocol,
    SaveCustomFormatInput, SaveDelayProfileInput, SaveProfileSyncSourceInput,
    SaveQualityProfileInput, SaveReleaseProfileInput, TargetListFilter,
    UpdateQualityDefinitionInput, UpdateVersionTargetInput, UpsertAliasInput,
    UpsertCollectionInput, UpsertCollectionPartInput, UpsertEpisodeInput, UpsertMediaFileInput,
    UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::PageRequest;
use marquee_domain::quality::{
    FormatCondition, QualityTierConfig, ScoreContext, SimpleProfileConfig,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, JobState, MediaType, MinimumAvailability, MonitorPreset,
    ProfileMode, ScanProfileMode, SeriesType, SourceKind, VirtualMediaType,
};
use marquee_integrations::metadata::{
    AniListNextAiring, AnimeCourAiring, FribbEntry, XemEpisodeMapping,
};
use marquee_integrations::quality_sync::{
    QualitySyncResult, SyncedCustomFormat, SyncedQualityProfile,
};
use tempfile::TempDir;

pub(super) async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime("phase_3a_test.sqlite").await
}

