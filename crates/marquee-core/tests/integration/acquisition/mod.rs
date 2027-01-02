//! Integration test suite for `AcquisitionService` (download clients, indexers, search, grabs, and CDH).
//!
//! Shared runtime, target setup, and qBittorrent mock helpers live here; domain test cases
//! are split across `clients_and_security`, `search_and_grab`, `delayed_grabs`, and `cdh`.

mod clients_and_security;
mod search_and_grab;
mod delayed_grabs;
mod cdh;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{Duration as ChronoDuration, Utc};
use marquee_core::{
    ActivityHistoryFilter, AddBlocklistInput, AppRuntime, CoreError, CreateLibraryInput,
    CreateVersionTargetInput, GrabOutcome, GrabReleaseRequest, JOB_COMPLETED_DOWNLOAD_HANDLING,
    JOB_RSS_SYNC, PreferredProtocol, SaveDelayProfileInput, SaveDownloadClientInput,
    SaveIndexerInput, SaveQualityProfileInput, SaveReleaseProfileInput, SaveRemotePathMappingInput,
    UpsertEpisodeInput, UpsertMediaFileInput, UpsertMovieInput, UpsertSeasonInput,
    UpsertSeriesInput,
};
use marquee_db::entities::{
    active_download_claims, download_clients, indexers, outbox_events, pending_delayed_grabs,
    tracked_downloads, version_targets,
};
use marquee_db::PageRequest;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::{FormatCondition, QualityTierConfig};
use marquee_domain::{
    ActivityEventType, DelayedGrabState, DownloadClientType, DownloadProtocol, DownloadState,
    EpisodeOrdering, ExternalIdProvider, FreeleechMode, IndexerProtocol, JobState, MediaType,
    MinimumAvailability, MonitorPreset, ProfileMode, QueueClass, ScanProfileMode, SeriesType,
    SourceKind, VirtualMediaType,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub(super) async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe("phase_3c_test.sqlite", true).await
}

pub(super) async fn setup_movie_target(
    rt: &AppRuntime,
    root_path: &std::path::Path,
) -> (
    marquee_core::LibraryView,
    marquee_core::MediaItemDetail,
    marquee_core::QualityProfileView,
    marquee_core::VersionTargetDetail,
) {
    let cf_dv = rt
        .quality
        .create_custom_format(marquee_core::SaveCustomFormatInput {
            name: "DV".to_string(),
            description: None,
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV".to_string(),
                condition_type: "hdr".to_string(),
                pattern: "^DV$".to_string(),
                negate: false,
                required: true,
            }],
        })
        .await
        .unwrap();

    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Movie 4K".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "Remux-2160p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "WEBDL-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
            ],
            format_scores: BTreeMap::from([(cf_dv.id, 500)]),
            simple_config: None,
        })
        .await
        .unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(prof.id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![root_path.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Inception".to_string(),
            year: Some(2010),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(148),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "27205".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Inception (2010)".to_string(),
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    (lib, movie, prof, target)
}

pub(super) async fn mount_qbit_auth_and_version(srv: &MockServer, version: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string(version))
        .mount(srv)
        .await;
}

