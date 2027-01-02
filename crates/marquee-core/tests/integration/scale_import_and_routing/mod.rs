//! Multi-library routing, scale import, conflict policy, and series reconciliation tests.
//!
//! Shared library/profile/catalog fixture helpers live here; tests are split into:
//! - `scale_matrix`: 150-movie + 10-show end-to-end multi-library import & routing matrix.
//! - `reconcile_chunking`: fast DB-only >1,000-row `preview_reconcile` SQL chunking guard.
//! - `conflict_and_rules`: `ImportConflictPolicy`, `VersionFolderLayout`, and routing
//!   rule condition/upgrade permutations.
//! - `series_reconcile`: TV show multi-versioning, retag, and reconcile permutations.

mod conflict_and_rules;
mod reconcile_chunking;
mod scale_matrix;
mod series_reconcile;

pub(super) use std::collections::{BTreeMap, HashMap};
pub(super) use std::path::Path;
pub(super) use std::sync::Arc;
pub(super) use std::time::Instant;

pub(super) use marquee_core::{
    AppRuntime, CreateLibraryInput, CreateRoutingRuleInput, CreateVersionTargetInput,
    EvaluateRoutingInput, ImportFileRequest, ImportMode, LibraryBrowseQuery, LibraryView,
    MoveCollisionAction, MoveTargetRequest, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    ReconcilePreviewFilter, RootFolderView, SaveQualityProfileInput, UpdateVersionTargetInput,
    UpsertEpisodeInput, UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput, VersionsSettings,
};
pub(super) use marquee_db::entities::{
    activity_history, episodes, media_file_episodes, media_files, outbox_events,
};
pub(super) use marquee_domain::quality::QualityTierConfig;
pub(super) use marquee_domain::{
    CollisionLevel, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId, HdrMatchMode,
    ImportConflictPolicy, MediaItemId, MediaType, MinimumAvailability, MonitorPreset, ProfileMode,
    QualityProfileId, RoutingConditions, RoutingMode, RoutingStage, ScanProfileMode, SeriesType,
    SourceKind, VersionFolderLayout, VirtualMediaType,
};
pub(super) use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
pub(super) use tempfile::TempDir;
pub(super) use tokio_util::sync::CancellationToken;

pub(super) async fn test_runtime(db_name: &str, use_hardlinks: bool) -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe(db_name, use_hardlinks).await
}

pub(super) fn tier(name: &str) -> QualityTierConfig {
    QualityTierConfig {
        preferred_mb_per_min: None,
        name: name.to_string(),
        allowed: true,
        min_mb_per_min: None,
        max_mb_per_min: None,
        group: None,
    }
}

pub(super) async fn create_library_with_root(
    rt: &AppRuntime,
    dir: &TempDir,
    name: &str,
    folder_slug: &str,
    media_type: MediaType,
    default_profile: Option<QualityProfileId>,
    use_season_folders: bool,
) -> (LibraryView, RootFolderView) {
    let root_path = dir.path().join(folder_slug);
    std::fs::create_dir_all(&root_path).unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: name.to_string(),
            media_type,
            default_quality_profile_id: default_profile,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: use_season_folders,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf = rt
        .libraries
        .add_root_folder(lib.id, &root_path.to_string_lossy(), true)
        .await
        .unwrap();
    (lib, rf)
}

pub(super) async fn create_profiles(
    rt: &AppRuntime,
) -> (
    QualityProfileId,
    QualityProfileId,
    QualityProfileId,
    QualityProfileId,
) {
    let movie_all = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Movie 4K+1080p".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                tier("Remux-2160p"),
                tier("WEBDL-2160p"),
                tier("Bluray-1080p"),
                tier("WEBDL-1080p"),
            ],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let movie_1080 = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Movie 1080p Only".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![tier("Bluray-1080p"), tier("WEBDL-1080p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let tv_1080 = rt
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
            qualities: vec![tier("WEBDL-1080p"), tier("WEBDL-720p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let tv_4k = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV 4K".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![tier("WEBDL-2160p")],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    (movie_all.id, movie_1080.id, tv_1080.id, tv_4k.id)
}

pub(super) async fn genre_id_by_name(rt: &AppRuntime, name: &str) -> GenreId {
    rt.read_models
        .list_genres()
        .await
        .unwrap()
        .into_iter()
        .find(|(_, g)| g.eq_ignore_ascii_case(name))
        .map(|(id, _)| id)
        .unwrap_or_else(|| panic!("expected genre '{name}' to exist"))
}

pub(super) async fn list_show_episodes(
    rt: &AppRuntime,
    media_item_id: MediaItemId,
) -> Vec<(EpisodeId, i32, i32)> {
    episodes::Entity::find()
        .filter(episodes::Column::MediaItemId.eq(media_item_id.as_i64()))
        .order_by_asc(episodes::Column::SeasonNumber)
        .order_by_asc(episodes::Column::EpisodeNumber)
        .all(rt.db.read().conn())
        .await
        .unwrap()
        .into_iter()
        .map(|e| (EpisodeId::new(e.id), e.season_number, e.episode_number))
        .collect()
}
