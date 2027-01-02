//! Integration test suite for `ScannerService` and `ImportService` (scanning, imports, and organize/rename).
//!
//! Shared profile fixtures live here; tests are split into `scanner` and `importer_and_organize`.

mod scanner;
mod importer_and_organize;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use marquee_core::media_fs::{ensure_within_root, resolve_target_dir};
use marquee_core::{
    AppRuntime, CoreError, CreateLibraryInput, CreateVersionTargetInput, EnqueueJobRequest,
    ImportFileRequest, ImportMode, JOB_LIBRARY_SCAN, JOB_RECYCLE_BIN_CLEANUP,
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    SaveQualityProfileInput, ScanOptions, TransferOutcome, UpsertEpisodeInput,
    UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::entities::{activity_history, outbox_events};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    DownloadProtocol, EpisodeOrdering, ExternalIdProvider, JobState, MediaType, MinimumAvailability,
    MonitorPreset, ProfileMode, QueueClass, ScanProfileMode, SeriesType, SourceKind,
    VirtualMediaType,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

pub(super) async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe("phase_3b_test.sqlite", true).await
}

pub(super) async fn create_movie_and_tv_profiles(
    rt: &AppRuntime,
) -> (marquee_domain::QualityProfileId, marquee_domain::QualityProfileId) {
    let movie_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Movie 4K Cutoff".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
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
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let tv_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV 1080p".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "WEBDL-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    (movie_prof.id, tv_prof.id)
}

