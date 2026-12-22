//! Integration test suite for read models, IAM/external auth, media servers, notifications, and system backups.
//!
//! Shared runtime bootstrap lives here; tests are split into `read_models`, `iam_and_auth`,
//! and `integrations_and_system`.

mod read_models;
mod iam_and_auth;
mod integrations_and_system;
mod tvdb_and_relay;

use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use marquee_core::{
    AppRuntime, AuditLogFilter, AutomationSettings, BrowseSortField, CreateLibraryInput,
    CreateUserInput, CreateVersionTargetInput, GeneralSettings, ImportFileRequest, ImportMode,
    LibraryBrowseQuery, MediaCatalogFilter, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    OUTBOX_TOPIC_NOTIFICATION_DISPATCH, OutboxDispatcher, OutboxEventInput, PageRequest,
    PermissionOverrideInput, SaveMediaServerInput,
    SaveNotificationChannelInput, SaveQualityProfileInput, SaveRoleInput, SaveVirtualLibraryInput,
    SetupRequest, SortDirection, UpdateAuthSettingsInput, UpdateMetadataSettingsInput,
    UpdateUserInput, UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
    VirtualLibraryRules, WantedFilter,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaServerType, MediaType, MinimumAvailability,
    MonitorPreset, NotificationChannelType, PermissionEffect, ProfileMode, ScanProfileMode,
    SeriesType, SourceKind, VirtualMediaType,
};
use marquee_integrations::{ChannelPublicConfig, ChannelSecretConfig, PathMapping};

pub(super) async fn boot_runtime() -> (Box<AppRuntime>, TempDir) {
    let (rt, dir) = Box::pin(crate::common::boot_runtime_with_data_dir("phase4a.db")).await;
    (Box::new(rt), dir)
}

