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

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe("phase_3b_test.sqlite", true).await
}

async fn create_movie_and_tv_profiles(
    rt: &AppRuntime,
) -> (marquee_domain::QualityProfileId, marquee_domain::QualityProfileId) {
    let movie_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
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
                    name: "Remux-2160p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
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
            name: "TV 1080p".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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

#[tokio::test]
async fn scanner_indexes_movie_and_series_detects_unmatched_and_prunes_missing() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, tv_prof) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Movie catalog item + target
    let dune = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "438631".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let movie_folder = movies_root.join("Dune (2021)");
    std::fs::create_dir_all(&movie_folder).unwrap();
    let movie_file = movie_folder.join("Dune.2021.1080p.BluRay.x264-GROUP.mkv");
    std::fs::write(&movie_file, b"fake-movie-bytes-12345").unwrap();
    // Sample and unmatched files
    let sample_dir = movie_folder.join("Sample");
    std::fs::create_dir_all(&sample_dir).unwrap();
    std::fs::write(sample_dir.join("sample.mkv"), b"sample").unwrap();
    let unmatched_dir = movies_root.join("Unmatched Movie (2024)");
    std::fs::create_dir_all(&unmatched_dir).unwrap();
    std::fs::write(
        unmatched_dir.join("Unmatched.Movie.2024.2160p.WEB-DL.mkv"),
        b"unmatched-video",
    )
    .unwrap();

    let dune_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: dune.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Dune (2021)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Series catalog item + episodes + target
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Good News About Hell".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(57),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Half Loop".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    },
                    UpsertEpisodeInput {
                        episode_number: 3,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("In Perpetuity".to_string()),
                        overview: None,
                        air_date: Some("2022-02-25".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    },
                ],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();

    let show_dir = tv_root.join("Severance (2022)").join("Season 01");
    std::fs::create_dir_all(&show_dir).unwrap();
    let multi_ep_file = show_dir.join("Severance.S01E01E02.1080p.WEB-DL.mkv");
    std::fs::write(&multi_ep_file, b"s01e01e02").unwrap();
    // Anime extra should be ignored by scanner
    std::fs::write(show_dir.join("NCOP1.mkv"), b"creditless-op").unwrap();

    let show_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: Some(tv_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // First scan of movies library (indexes existing Dune target AND discovers Unmatched Movie)
    let mov_rep1 = rt
        .scanner
        .scan_library(
            mov_lib.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(mov_rep1.targets_scanned, 2);
    assert_eq!(mov_rep1.items_discovered, 1);
    assert_eq!(mov_rep1.files_scanned, 2);
    assert_eq!(mov_rep1.files_added, 2);
    assert_eq!(mov_rep1.files_pruned, 0);
    assert_eq!(mov_rep1.unmatched_files.len(), 1);
    assert!(
        mov_rep1.unmatched_files[0]
            .relative_path
            .contains("Unmatched.Movie.2024")
    );

    let dune_after = rt.targets.get_target(dune_vt.summary.id).await.unwrap();
    assert_eq!(dune_after.summary.file_count, 1);
    assert_eq!(dune_after.summary.best_resolution.as_deref(), Some("1080p"));
    assert!(!dune_after.summary.cutoff_met); // 1080p < Remux-2160p cutoff

    // Second scan of movies library -> incremental skip (both targets unchanged)
    let mov_rep2 = rt
        .scanner
        .scan_library(
            mov_lib.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(mov_rep2.items_discovered, 0);
    assert_eq!(mov_rep2.files_added, 0);
    assert_eq!(mov_rep2.files_updated, 0);
    assert_eq!(mov_rep2.files_unchanged, 2);

    // Scan TV library -> multi-episode file covers E01 + E02, E03 still missing, NCOP1 ignored
    let tv_rep = rt
        .scanner
        .scan_library(
            tv_lib.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(tv_rep.files_added, 1);
    let show_after = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    assert_eq!(show_after.summary.file_count, 1);
    assert_eq!(show_after.summary.monitored_episode_count, 3);
    assert_eq!(show_after.summary.available_episode_count, 2);
    assert_eq!(show_after.summary.missing_monitored_count, 1);

    // Enable unmonitor_deleted_media, remove the movie file from disk, and rescan
    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.unmonitor_deleted_media = true;
    rt.importer.update_media_management_config(cfg).await.unwrap();
    std::fs::remove_file(&movie_file).unwrap();

    let mov_rep3 = rt
        .scanner
        .scan_target(
            dune_vt.summary.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(mov_rep3.files_pruned, 1);

    let dune_pruned = rt.targets.get_target(dune_vt.summary.id).await.unwrap();
    assert_eq!(dune_pruned.summary.file_count, 0);
    assert!(!dune_pruned.summary.monitored);
}

#[tokio::test]
async fn importer_hardlink_sidecar_upgrade_recycle_bin_outbox_and_history() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let downloads_dir = dir.path().join("downloads");
    let recycle_dir = dir.path().join("recycle_bin");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();
    std::fs::create_dir_all(&recycle_dir).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    cfg.use_hardlinks = true;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let blade = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Blade Runner".to_string(),
            year: Some(1982),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(117),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "78".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: blade.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Blade Runner (1982)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: Some("Final Cut".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // 1. Import 1080p BluRay + matching .en.srt sidecar
    let dl_1080 = downloads_dir.join("Blade.Runner.1982.Final.Cut.1080p.BluRay.x264-CTRLHD.mkv");
    let dl_sub = downloads_dir.join("Blade.Runner.1982.Final.Cut.1080p.BluRay.x264-CTRLHD.en.srt");
    std::fs::write(&dl_1080, b"1080p-stream").unwrap();
    std::fs::write(&dl_sub, b"1\n00:00:01,000 --> 00:00:02,000\nWake up.\n").unwrap();

    let res1 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: dl_1080.clone(),
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Auto,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: Some(DownloadProtocol::Torrent),
            indexer_name: Some("BTN".to_string()),
            download_client_name: Some("qBittorrent".to_string()),
        })
        .await
        .unwrap();

    assert!(!res1.is_upgrade);
    assert!(matches!(
        res1.transfer_outcome,
        TransferOutcome::Hardlinked | TransferOutcome::Reflinked | TransferOutcome::Copied
    ));
    assert!(res1.destination_path.exists());
    assert!(res1.relative_path.contains("Blade Runner (1982)"));
    assert!(res1.relative_path.contains("{edition-Final Cut}"));
    assert!(res1.relative_path.contains("BluRay-1080p"));
    assert_eq!(res1.extra_files_imported.len(), 1);
    assert!(res1.extra_files_imported[0].ends_with(".en.srt"));
    assert!(dl_1080.exists()); // hardlink/copy kept source intact

    let after1 = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(after1.summary.file_count, 1);
    assert_eq!(after1.summary.best_resolution.as_deref(), Some("1080p"));
    assert!(!after1.summary.cutoff_met);

    // 2. Upgrade to 2160p Remux -> moves old 1080p file to recycle bin
    let dl_2160 = downloads_dir.join("Blade.Runner.1982.Final.Cut.2160p.UHD.BluRay.REMUX.DV.HDR10.TrueHD.Atmos.7.1.HEVC-FraMeSToR.mkv");
    std::fs::write(&dl_2160, b"2160p-remux-stream").unwrap();

    let res2 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: dl_2160.clone(),
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: Some(DownloadProtocol::Usenet),
            indexer_name: Some("NZBgeek".to_string()),
            download_client_name: Some("SABnzbd".to_string()),
        })
        .await
        .unwrap();

    assert!(res2.is_upgrade);
    assert!(matches!(
        res2.transfer_outcome,
        TransferOutcome::Copied | TransferOutcome::Reflinked
    ));
    assert!(res2.destination_path.exists());
    assert_eq!(res2.replaced_files, vec![res1.relative_path.clone()]);
    assert_eq!(res2.recycled_paths.len(), 1);
    assert!(res2.recycled_paths[0].exists());
    assert!(!res1.destination_path.exists());

    let after2 = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(after2.summary.file_count, 1);
    assert_eq!(after2.summary.best_resolution.as_deref(), Some("2160p"));
    assert!(after2.summary.cutoff_met);

    // Check activity_history & outbox_events
    let conn = rt.db.read().conn();
    let history = activity_history::Entity::find()
        .order_by_asc(activity_history::Column::Id)
        .all(conn)
        .await
        .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].event_type, "imported");
    assert_eq!(history[1].event_type, "upgraded");

    let outbox = outbox_events::Entity::find()
        .order_by_asc(outbox_events::Column::Id)
        .all(conn)
        .await
        .unwrap();
    assert!(
        outbox
            .iter()
            .any(|o| o.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH)
    );
    assert!(
        outbox
            .iter()
            .any(|o| o.topic == OUTBOX_TOPIC_NOTIFICATION_DISPATCH)
    );
}

#[tokio::test]
async fn importer_series_multi_episode_and_organize_preview_apply() {
    let (dir, rt) = test_runtime().await;
    let (_, tv_prof) = create_movie_and_tv_profiles(&rt).await;

    let tv_root = dir.path().join("tv");
    let downloads_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&tv_root).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();

    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Andor".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Disney+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "83867".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-09-21".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Kassa".to_string()),
                        overview: None,
                        air_date: Some("2022-09-21".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(42),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("That Would Be Me".to_string()),
                        overview: None,
                        air_date: Some("2022-09-21".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(38),
                    },
                ],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();

    let show_detail = rt.catalog.get_item(show.id).await.unwrap();
    let ep_ids: Vec<_> = show_detail.seasons[0]
        .episodes
        .iter()
        .map(|e| e.id)
        .collect();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Andor (2022)".to_string(),
            quality_profile_id: Some(tv_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let dl_path = downloads_dir.join("Andor.S01E01-E02.1080p.DSNP.WEB-DL.DDP5.1.H.264-FLUX.mkv");
    std::fs::write(&dl_path, b"andor-multi-ep").unwrap();

    let imported = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: dl_path,
            version_target_id: vt.summary.id,
            episode_ids: ep_ids.clone(),
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    assert_eq!(imported.transfer_outcome, TransferOutcome::Moved);
    assert!(imported.relative_path.starts_with("Season 01/"));
    assert!(imported.relative_path.contains("S01E01-E02"));
    assert_eq!(imported.media_file.episode_ids.len(), 2);

    // Switch naming config to clean Plex style -> preview_organize -> apply_organize
    let mut plex_cfg = MediaManagementConfig::preset_plex();
    plex_cfg.use_ffprobe = false;
    rt.importer
        .update_media_management_config(plex_cfg)
        .await
        .unwrap();

    let preview = rt.importer.preview_organize(vt.summary.id).await.unwrap();
    assert_eq!(preview.len(), 1);
    assert!(preview[0].changed);
    assert!(
        !preview[0].proposed_relative_path.contains("FLUX"),
        "expected Plex format without release group, got {}",
        preview[0].proposed_relative_path
    );

    let applied = rt.importer.apply_organize(vt.summary.id).await.unwrap();
    assert_eq!(applied.renamed_count, 1);

    let vt_after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(
        vt_after.files[0].relative_path,
        preview[0].proposed_relative_path
    );
    assert!(
        tv_root
            .join("Andor (2022)")
            .join(&vt_after.files[0].relative_path)
            .exists()
    );
    assert!(!imported.destination_path.exists());

    let conn = rt.db.read().conn();
    let relocated = activity_history::Entity::find()
        .filter(activity_history::Column::EventType.eq("relocated"))
        .all(conn)
        .await
        .unwrap();
    assert_eq!(relocated.len(), 1);
}

#[tokio::test]
async fn importer_enforces_read_only_mode_hygiene_and_path_confinement() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let downloads_dir = dir.path().join("downloads");
    let outside_dir = dir.path().join("outside");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // Path confinement & symlink escape tests
    let trav = resolve_target_dir(&movies_root, "../outside");
    assert!(matches!(trav, Err(CoreError::Validation { .. })));
    let abs_escape = ensure_within_root(&movies_root, &outside_dir.join("secret.mkv"));
    assert!(matches!(abs_escape, Err(CoreError::Validation { .. })));

    #[cfg(unix)]
    {
        let link_path = movies_root.join("escape_link");
        std::os::unix::fs::symlink(&outside_dir, &link_path).unwrap();
        let sym_res = ensure_within_root(&movies_root, &link_path.join("movie.mkv"));
        assert!(matches!(sym_res, Err(CoreError::Validation { .. })));
    }

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Alien".to_string(),
            year: Some(1979),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(117),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "348".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Alien (1979)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let good_dl = downloads_dir.join("Alien.1979.1080p.BluRay.mkv");
    std::fs::write(&good_dl, b"alien").unwrap();

    // Read-Only Safe Mode blocks import, apply_organize, and cleanup_recycle_bin
    let mut ro_cfg = rt.importer.get_media_management_config().await.unwrap();
    ro_cfg.read_only_mode = true;
    rt.importer
        .update_media_management_config(ro_cfg)
        .await
        .unwrap();

    let err_import = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: good_dl.clone(),
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await;
    assert!(matches!(err_import, Err(CoreError::Forbidden(_))));
    assert!(matches!(
        rt.importer.apply_organize(vt.summary.id).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.importer.cleanup_recycle_bin().await,
        Err(CoreError::Forbidden(_))
    ));

    // Disable read-only mode and test malware extension block (.exe)
    let mut rw_cfg = rt.importer.get_media_management_config().await.unwrap();
    rw_cfg.read_only_mode = false;
    rt.importer
        .update_media_management_config(rw_cfg)
        .await
        .unwrap();

    let exe_dl = downloads_dir.join("Alien.1979.1080p.BluRay.exe");
    std::fs::write(&exe_dl, b"MZ-not-a-movie").unwrap();

    let err_hygiene = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: exe_dl,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Alien.1979.1080p.BluRay.exe".to_string()),
            protocol: Some(DownloadProtocol::Torrent),
            indexer_name: None,
            download_client_name: None,
        })
        .await;
    assert!(matches!(err_hygiene, Err(CoreError::Validation { .. })));

    let conn = rt.db.read().conn();
    let failed_rows = activity_history::Entity::find()
        .filter(activity_history::Column::EventType.eq("import_failed"))
        .all(conn)
        .await
        .unwrap();
    assert_eq!(failed_rows.len(), 1);
}

#[tokio::test]
async fn job_handlers_run_library_scan_and_recycle_bin_cleanup() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let recycle_bin = dir.path().join("recycle_bin");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&recycle_bin).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_bin.to_string_lossy().to_string());
    cfg.recycle_bin_cleanup_days = 7;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let heat = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Heat".to_string(),
            year: Some(1995),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(170),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "949".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let heat_dir = movies_root.join("Heat (1995)");
    std::fs::create_dir_all(&heat_dir).unwrap();
    std::fs::write(heat_dir.join("Heat.1995.2160p.UHD.BluRay.REMUX.mkv"), b"heat").unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: heat.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Heat (1995)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Seed expired and fresh files in recycle bin
    let old_bin_sub = recycle_bin.join("OldMovie");
    std::fs::create_dir_all(&old_bin_sub).unwrap();
    let expired_file = old_bin_sub.join("expired.mkv");
    {
        let f = std::fs::File::create(&expired_file).unwrap();
        use std::io::Write;
        (&f).write_all(b"old-bytes-12345").unwrap();
        let ten_days_ago = SystemTime::now() - Duration::from_secs(10 * 86_400);
        f.set_modified(ten_days_ago).unwrap();
    }
    let fresh_file = recycle_bin.join("fresh.mkv");
    std::fs::write(&fresh_file, b"keep-me").unwrap();

    let scan_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_SCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("scan:{}", mov_lib.id)),
            priority: 1,
            payload: json!({ "library_id": mov_lib.id }),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    let cleanup_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RECYCLE_BIN_CLEANUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("cleanup:recycle_bin".to_string()),
            priority: 1,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    let dispatched = rt.jobs.dispatch_due_once(&rt).await.unwrap();
    assert_eq!(dispatched, 2);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let s = rt.jobs.get(scan_job.job_id).await.unwrap();
        let c = rt.jobs.get(cleanup_job.job_id).await.unwrap();
        if !matches!(s.state, JobState::Queued | JobState::Running)
            && !matches!(c.state, JobState::Queued | JobState::Running)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for jobs to finish: scan={:?}, cleanup={:?}",
            s.state,
            c.state
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);

    let finished_scan = rt.jobs.get(scan_job.job_id).await.unwrap();
    assert_eq!(finished_scan.state, JobState::Succeeded);
    let vt_after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(vt_after.summary.file_count, 1);

    let finished_cleanup = rt.jobs.get(cleanup_job.job_id).await.unwrap();
    assert_eq!(finished_cleanup.state, JobState::Succeeded);
    assert!(!expired_file.exists());
    assert!(!old_bin_sub.exists()); // empty subdir pruned
    assert!(fresh_file.exists());
}

#[tokio::test]
async fn fs_scanner_importer_hardening() {
    use marquee_core::media_fs::{
        atomic_transfer_file, hash_dedup_key, move_to_recycle_bin_as, TransferMode,
    };

    let (dir, rt) = test_runtime().await;
    let (movie_prof, tv_prof) = create_movie_and_tv_profiles(&rt).await;

    // 1. Octal hardening against SUID / zero owner bits
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.chmod_folder = "4755".to_string();
    cfg.chmod_file = "0000".to_string();
    cfg.normalize();
    assert_eq!(cfg.chmod_folder, "755");
    assert_eq!(cfg.chmod_file, "644");

    // 2. Relative / root recycle_bin_path rejected
    let mut bad_cfg = cfg.clone();
    bad_cfg.recycle_bin_path = Some("relative/bin".to_string());
    assert!(matches!(
        rt.importer.update_media_management_config(bad_cfg).await,
        Err(CoreError::Validation { .. })
    ));

    // 3. ensure_within_root rejects dangling symlinks & in-root symlinks (Unix)
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    let recycle = dir.path().join("recycle");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&recycle).unwrap();

    #[cfg(unix)]
    {
        let dangling_link = root.join("dangling_link");
        std::os::unix::fs::symlink(outside.join("nonexistent.mkv"), &dangling_link).unwrap();
        assert!(ensure_within_root(&root, &dangling_link.join("child.mkv")).is_err());

        let inner_target = root.join("real.mkv");
        std::fs::write(&inner_target, b"data").unwrap();
        let inner_link = root.join("alias.mkv");
        std::os::unix::fs::symlink(&inner_target, &inner_link).unwrap();
        assert!(ensure_within_root(&root, &inner_link).is_err());
    }

    // 4. atomic_transfer_file non-canonical spelling returns AlreadyInPlace; recycle updates mtime
    let sample = root.join("same.mkv");
    std::fs::write(&sample, b"video").unwrap();
    let alt_spelling = root.join(".").join("same.mkv");
    let outcome = atomic_transfer_file(&alt_spelling, &sample, TransferMode::Move, None).unwrap();
    assert_eq!(outcome, TransferOutcome::AlreadyInPlace);
    assert!(sample.exists());

    // Old file recycled gets refreshed recent mtime
    let stale_file = root.join("old_movie.mkv");
    std::fs::write(&stale_file, b"old").unwrap();
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&stale_file) {
        let _ = f.set_modified(SystemTime::now() - Duration::from_secs(40 * 86_400));
    }
    let recycled = move_to_recycle_bin_as(&stale_file, &stale_file, &root, &recycle).unwrap();
    let rec_age = SystemTime::now()
        .duration_since(std::fs::metadata(&recycled).unwrap().modified().unwrap())
        .unwrap_or_default();
    assert!(rec_age < Duration::from_secs(60));

    // 5. Outbox dedup key hashing stays well below VARCHAR(255) for deep paths
    let deep_path = "/media/".to_string() + &"nested_dir/".repeat(40);
    let key = hash_dedup_key("refresh", &deep_path);
    assert!(key.len() < 80);

    // 6. In-place re-import with replace_existing = true is NOT reported as an upgrade
    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Mov 3H".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let mov_item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "InPlaceCheck".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "554433".to_string())],
            aliases: vec![],
            genres: vec![],
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            synced_now: false,
        })
        .await
        .unwrap();
    let mov_target_dir = root.join("InPlaceCheck (2024)");
    std::fs::create_dir_all(&mov_target_dir).unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov_item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "InPlaceCheck (2024)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();
    let existing_mov = mov_target_dir.join("InPlaceCheck (2024).mkv");
    std::fs::write(&existing_mov, b"moviebytes").unwrap();

    let mut prod_cfg = MediaManagementConfig::preset_trash();
    prod_cfg.use_ffprobe = false;
    prod_cfg.rename_movies = false;
    rt.importer.update_media_management_config(prod_cfg).await.unwrap();

    rt.scanner
        .scan_target(vt.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    let reimport = rt
        .importer
        .import_file(ImportFileRequest {
            version_target_id: vt.summary.id,
            source_path: existing_mov.clone(),
            source_title: None,
            episode_ids: vec![],
            mode: ImportMode::Auto,
            replace_existing: true,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
            tracked_download_id: None,
        })
        .await
        .unwrap();
    assert_eq!(reimport.transfer_outcome, TransferOutcome::AlreadyInPlace);
    assert!(!reimport.is_upgrade);

    // 7. Empty root mountpoint guard: if root is completely empty, rescan does NOT prune existing DB file
    std::fs::remove_dir_all(&mov_target_dir).unwrap();
    let _ = std::fs::remove_file(&sample);
    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(root.join("dangling_link"));
        let _ = std::fs::remove_file(root.join("alias.mkv"));
        let _ = std::fs::remove_file(root.join("real.mkv"));
    }
    let after_empty_root = rt
        .scanner
        .scan_target(vt.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(after_empty_root.files_pruned, 0);
    assert_eq!(rt.targets.get_target(vt.summary.id).await.unwrap().summary.file_count, 1);

    // 8. Scene offset should NOT double-match two episodes for a single file + manual episode preserve
    let tv_root = dir.path().join("tv_3h");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV 3H".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof),
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            series_type: SeriesType::Standard,
            title: "Scene Offset Show".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("en".to_string()),
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "991234".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: None,
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(24),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: Some(1),
                        scene_episode_number: Some(1),
                        scene_absolute_number: None,
                        title: Some("Ep 2 with Scene Ep 1".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(24),
                    },
                ],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let show_dir = tv_root.join("Scene Offset Show (2024)/Season 01");
    std::fs::create_dir_all(&show_dir).unwrap();
    std::fs::write(show_dir.join("Scene.Offset.Show.S01E01.1080p.WEB-DL.mkv"), b"ep1").unwrap();
    let show_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Scene Offset Show (2024)".to_string(),
            quality_profile_id: Some(tv_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();
    rt.scanner
        .scan_target(show_vt.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    let detail = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].episode_ids.len(), 1);
    assert_eq!(detail.summary.available_episode_count, 1);
}

#[tokio::test]
async fn standalone_movie_organize_and_minimum_free_space_guard() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;
    let movie_root = dir.path().join("movies_standalone");
    let downloads = dir.path().join("downloads_standalone");
    std::fs::create_dir_all(&movie_root).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Standalone Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movie_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Standalone movie file placed directly inside the root folder (folder_path == filename).
    let raw_file = movie_root.join("Inception.2010.1080p.BluRay.x264-GRP.mkv");
    std::fs::write(&raw_file, b"movie-bytes").unwrap();

    let scan_report = rt
        .scanner
        .scan_library(mov_lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(scan_report.items_discovered, 1);
    assert_eq!(scan_report.files_added, 1);

    let targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter {
                library_id: Some(mov_lib.id),
                ..Default::default()
            },
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(targets.items.len(), 1);
    let vt_id = targets.items[0].id;

    // AUD-B5-001: apply_organize must rename the standalone movie file and update folder_path.
    let org = rt.importer.apply_organize(vt_id).await.unwrap();
    assert_eq!(org.renamed_count, 1);
    assert_eq!(org.skipped_count, 0);
    let vt_after = rt.targets.get_target(vt_id).await.unwrap();
    assert_eq!(vt_after.files.len(), 1);
    assert_eq!(vt_after.summary.folder_path, vt_after.files[0].relative_path);
    assert!(movie_root.join(&vt_after.files[0].relative_path).is_file());

    // AUD-B5-002: minimum_free_space_mb guard rejects imports when disk space is below threshold.
    #[cfg(unix)]
    {
        let mut cfg = rt.importer.get_media_management_config().await.unwrap();
        cfg.use_ffprobe = false;
        cfg.minimum_free_space_mb = u64::MAX / (1024 * 1024);
        rt.importer.update_media_management_config(cfg).await.unwrap();

        let src = downloads.join("Inception.2010.2160p.BluRay.REMUX.mkv");
        std::fs::write(&src, b"uhd-bytes").unwrap();
        let err = rt
            .importer
            .import_file(ImportFileRequest {
                source_path: src,
                version_target_id: vt_id,
                episode_ids: vec![],
                mode: ImportMode::Copy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: None,
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .expect_err("expected insufficient free disk space rejection");
        assert!(
            err.to_string().contains("Insufficient free disk space"),
            "unexpected error: {err}"
        );
    }
}

#[tokio::test]
async fn scanner_shared_folder_sibling_targets_do_not_steal_each_others_files() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies_shared");
    let downloads = dir.path().join("downloads_shared");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&downloads).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.use_ffprobe = false;
    cfg.rename_movies = false;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Shared Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let item = rt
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

    let vt_1080 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "Inception (2010)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let vt_4k = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "4K HDR".to_string(),
            folder_path: "Inception (2010)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let src_1080 = downloads.join("Inception.2010.1080p.BluRay.x264-GRP.mkv");
    let src_4k = downloads.join("Inception.2010.2160p.UHD.BluRay.REMUX.DV.HDR10-GRP.mkv");
    std::fs::write(&src_1080, b"1080p-bytes").unwrap();
    std::fs::write(&src_4k, b"4k-hdr-bytes-longer").unwrap();

    let imp_1080 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_1080,
            version_target_id: vt_1080.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let imp_4k = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_4k,
            version_target_id: vt_4k.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    // Rescan both sibling targets sharing "Inception (2010)".
    let rep_1080 = rt
        .scanner
        .scan_target(
            vt_1080.summary.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let rep_4k = rt
        .scanner
        .scan_target(
            vt_4k.summary.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(rep_1080.files_scanned, 1);
    assert_eq!(rep_1080.files_added, 0);
    assert_eq!(rep_4k.files_scanned, 1);
    assert_eq!(rep_4k.files_added, 0);

    let after_1080 = rt.targets.get_target(vt_1080.summary.id).await.unwrap();
    let after_4k = rt.targets.get_target(vt_4k.summary.id).await.unwrap();
    assert_eq!(after_1080.files.len(), 1);
    assert_eq!(after_1080.files[0].relative_path, imp_1080.relative_path);
    assert_eq!(after_4k.files.len(), 1);
    assert_eq!(after_4k.files[0].relative_path, imp_4k.relative_path);
}

#[tokio::test]
async fn routing_rule_blocks_standalone_root_folder_delete_and_counts_tag_usage() {
    use chrono::Utc;
    use marquee_db::entities::{library_routing_rule_tags, library_routing_rules};
    use sea_orm::{ActiveModelTrait, Set};

    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;
    let root = dir.path().join("movies_routed");
    std::fs::create_dir_all(&root).unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Routed Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = mov_lib.root_folders[0].id;
    let tag = rt.tags.create("kids").await.unwrap();

    let now = Utc::now().fixed_offset();
    let rule_id = rt
        .db
        .write_tx(|tx| {
            let lib_raw = mov_lib.id.as_i64();
            let rf_raw = rf_id.as_i64();
            let tag_raw = tag.id.as_i64();
            Box::pin(async move {
                let rule = library_routing_rules::ActiveModel {
                    name: Set("Kids Rule".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    media_type: Set("movie".to_string()),
                    target_library_id: Set(lib_raw),
                    target_root_folder_id: Set(rf_raw),
                    default_label: Set(Some("Kids".to_string())),
                    conditions_json: Set("{}".to_string()),
                    relocate_on_import: Set(false),
                    auto_move_on_retag: Set(false),
                    import_conflict_policy: Set("warn_keep_current".to_string()),
                    apply_to_unified_arr: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                library_routing_rule_tags::ActiveModel {
                    rule_id: Set(rule.id),
                    tag_id: Set(tag_raw),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(rule.id)
            })
        })
        .await
        .unwrap();

    // TagService must report routing_rules = 1 in list() and total_usages = 1.
    let listed = rt.tags.list().await.unwrap();
    let kids = listed.iter().find(|t| t.id == tag.id).unwrap();
    assert_eq!(kids.routing_rules, 1);
    assert_eq!(kids.total_usages, 1);

    // Deleting the standalone root folder while referenced by a routing rule must fail with 409 Conflict.
    let del_err = rt.libraries.delete_root_folder(rf_id).await;
    assert!(
        matches!(del_err, Err(CoreError::Conflict(ref msg)) if msg.contains("routing rule")),
        "expected Conflict mentioning routing rule, got {del_err:?}"
    );

    // Deleting the routing rule clears the tag usage and unblocks delete_root_folder.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                library_routing_rules::Entity::delete_by_id(rule_id)
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();

    let listed_after = rt.tags.list().await.unwrap();
    let kids_after = listed_after.iter().find(|t| t.id == tag.id).unwrap();
    assert_eq!(kids_after.routing_rules, 0);
    assert_eq!(kids_after.total_usages, 0);

    rt.libraries.delete_root_folder(rf_id).await.unwrap();
}

#[tokio::test]
async fn scan_library_best_match_assigns_matching_simple_profiles_to_multi_version_targets() {
    let (dir, rt) = test_runtime().await;

    let make_tiers = |allowed: &[&str]| {
        marquee_domain::quality::default_all_tiers(false)
            .into_iter()
            .map(|mut t| {
                if allowed.contains(&t.name.as_str()) {
                    t.allowed = true;
                }
                t
            })
            .collect::<Vec<_>>()
    };
    let make_simple_tiers = |allowed: &[&str]| {
        let mut tiers = make_tiers(allowed);
        marquee_domain::quality::apply_simple_stage_groups("movie", &mut tiers);
        tiers
    };

    let prof_1080_web = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Simple 1080p WEB".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: make_simple_tiers(&["WEBDL-1080p", "WEBRip-1080p", "WEBDL-720p"]),
            format_scores: BTreeMap::new(),
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig {
                enabled: true,
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    let prof_4k_remux = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Simple 4K Remux".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: make_simple_tiers(&[
                "Remux-2160p",
                "Bluray-2160p",
                "WEBDL-2160p",
                "WEBDL-1080p",
            ]),
            format_scores: BTreeMap::new(),
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig {
                enabled: true,
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    // Advanced profile that also accepts Remux-2160p — must be ignored by BestMatch
    let _prof_advanced = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Advanced 4K Remux".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: make_tiers(&["Remux-2160p"]),
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();

    let root = dir.path().join("movies-best-match");
    let v1080_dir = root.join("Dune (2021) [1080p]");
    let v4k_dir = root.join("Dune (2021) [2160p]");
    std::fs::create_dir_all(&v1080_dir).unwrap();
    std::fs::create_dir_all(&v4k_dir).unwrap();
    std::fs::write(
        v1080_dir.join("Dune.2021.1080p.WEBRip.DDP5.1.H.264-GRP.mkv"),
        vec![0u8; 4096],
    )
    .unwrap();
    std::fs::write(
        v4k_dir.join("Dune.2021.2160p.UHD.BluRay.REMUX.TrueHD.Atmos-FraMeSToR.mkv"),
        vec![0u8; 4096],
    )
    .unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Best Match Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::BestMatch,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let report = rt
        .scanner
        .scan_library(
            lib.id,
            ScanOptions {
                force_reprobe: false,
                prune_missing: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(report.items_discovered, 2);

    let targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter {
                library_id: Some(lib.id),
                ..Default::default()
            },
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(targets.items.len(), 2);

    let t1080 = targets
        .items
        .iter()
        .find(|t| t.folder_path.contains("1080p"))
        .expect("1080p target");
    let t4k = targets
        .items
        .iter()
        .find(|t| t.folder_path.contains("2160p"))
        .expect("4K target");

    assert_eq!(t1080.quality_profile_id, Some(prof_1080_web.id));
    assert!(t1080.cutoff_met);
    assert_eq!(t4k.quality_profile_id, Some(prof_4k_remux.id));
    assert!(t4k.cutoff_met);
}

#[tokio::test]
async fn rescan_media_item_job_only_scans_that_items_targets_without_duplicating() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let heat_dir = movies_root.join("Heat (1995)");
    let other_dir = movies_root.join("Collateral (2004)");
    std::fs::create_dir_all(&heat_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(heat_dir.join("Heat.1995.1080p.BluRay.mkv"), b"heat").unwrap();
    std::fs::write(
        other_dir.join("Collateral.2004.1080p.BluRay.mkv"),
        b"collateral",
    )
    .unwrap();

    let lib1 = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Primary".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let heat = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Heat".to_string(),
            year: Some(1995),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(170),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "949".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: heat.id,
            library_id: lib1.id,
            root_folder_id: lib1.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Heat (1995)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let rescan_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("rescan:media:{}", heat.id.as_i64())),
            priority: 5,
            payload: json!({ "media_item_id": heat.id }),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let j = rt.jobs.get(rescan_job.job_id).await.unwrap();
        if !matches!(j.state, JobState::Queued | JobState::Running) {
            assert_eq!(j.state, JobState::Succeeded);
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "rescan timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Heat's target was rescanned and indexed its file.
    let vt_after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(vt_after.summary.file_count, 1);

    // No other items or duplicate version targets were created.
    let all_targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter::default(),
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(all_targets.items.len(), 1);
    assert_eq!(all_targets.items[0].id, vt.summary.id);
}

#[tokio::test]
async fn delete_standalone_and_multi_version_movie_files_removes_from_disk_and_stays_gone_on_rescan()
{
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let movies_root = dir.path().join("movies");
    let dune_dir = movies_root.join("Dune (2021)");
    std::fs::create_dir_all(&dune_dir).unwrap();

    let standalone_file = movies_root.join("Arrival.2016.1080p.BluRay.mkv");
    let dune_1080 = dune_dir.join("Dune.2021.1080p.WEB-DL.mkv");
    let dune_4k = dune_dir.join("Dune.2021.2160p.UHD.BluRay.REMUX.mkv");
    std::fs::write(&standalone_file, b"arrival").unwrap();
    std::fs::write(&dune_1080, b"dune-1080").unwrap();
    std::fs::write(&dune_4k, b"dune-4k").unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let scan1 = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(scan1.items_discovered, 3);

    let targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter {
                library_id: Some(lib.id),
                ..Default::default()
            },
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(targets.items.len(), 3);

    let t_arrival = targets
        .items
        .iter()
        .find(|t| t.folder_path.contains("Arrival"))
        .expect("Arrival standalone target");
    let t_dune_1080 = targets
        .items
        .iter()
        .find(|t| t.folder_path.contains("1080p") && t.folder_path.contains("Dune"))
        .expect("Dune 1080p sibling target");
    let t_dune_4k = targets
        .items
        .iter()
        .find(|t| t.folder_path.contains("2160p") && t.folder_path.contains("Dune"))
        .expect("Dune 4K sibling target");

    // 1. Delete single media file from multi-version sibling target via remove_media_file.
    let detail_1080 = rt.targets.get_target(t_dune_1080.id).await.unwrap();
    assert_eq!(detail_1080.files.len(), 1);
    rt.targets
        .remove_media_file(detail_1080.files[0].id)
        .await
        .unwrap();
    assert!(!dune_1080.exists(), "remove_media_file must delete standalone/sibling file on disk");

    // 2. Delete second multi-version sibling target with delete_files = true.
    rt.targets
        .delete_target(t_dune_4k.id, true, false)
        .await
        .unwrap();
    assert!(!dune_4k.exists(), "delete_target(delete_files=true) must delete sibling file on disk");

    // 3. Delete standalone movie item with delete_files = true.
    rt.targets
        .delete_media_item(t_arrival.media_item_id, true, false)
        .await
        .unwrap();
    assert!(
        !standalone_file.exists(),
        "delete_media_item(delete_files=true) must delete standalone file on disk"
    );

    // Rescanning the library must NOT rediscover any deleted files.
    let scan2 = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(scan2.items_discovered, 0);
    assert_eq!(scan2.files_added, 0);
}

#[tokio::test]
async fn scan_library_does_not_duplicate_targets_owned_by_another_library_with_nested_root() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let parent_root = dir.path().join("media");
    let nested_root = parent_root.join("movies");
    let matrix_dir = nested_root.join("The Matrix (1999)");
    std::fs::create_dir_all(&matrix_dir).unwrap();
    std::fs::write(matrix_dir.join("The.Matrix.1999.1080p.BluRay.mkv"), b"matrix").unwrap();

    let lib_a = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Nested".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![nested_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let lib_b = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Parent".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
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
            root_folders: vec![parent_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let scan_a = rt
        .scanner
        .scan_library(lib_a.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(scan_a.items_discovered, 1);

    // Scanning lib_b whose root contains lib_a's target must not duplicate the target owned by lib_a.
    let scan_b = rt
        .scanner
        .scan_library(lib_b.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(scan_b.items_discovered, 0);

    let all_targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter::default(),
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(all_targets.items.len(), 1);
}

#[tokio::test]
async fn organize_skips_unmatched_tv_files_and_relocates_matching_sidecars() {
    let (dir, rt) = test_runtime().await;
    let (_, tv_prof) = create_movie_and_tv_profiles(&rt).await;

    let tv_root = dir.path().join("tv");
    let show_dir = tv_root.join("Severance (2022)");
    let old_dir = show_dir.join("Unsorted");
    std::fs::create_dir_all(&old_dir).unwrap();

    let ep_file = old_dir.join("Severance.S01E01.1080p.WEB-DL.mkv");
    let ep_sub = old_dir.join("Severance.S01E01.1080p.WEB-DL.en.srt");
    let ep_nfo = old_dir.join("Severance.S01E01.1080p.WEB-DL.nfo");
    let unmatched_file = show_dir.join("Behind.The.Scenes.Bonus.mkv");
    std::fs::write(&ep_file, b"episode-video").unwrap();
    std::fs::write(&ep_sub, b"1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    std::fs::write(&ep_nfo, b"<episodedetails/>").unwrap();
    std::fs::write(&unmatched_file, b"bonus-video").unwrap();

    let mut cfg = marquee_domain::naming::MediaManagementConfig::preset_plex();
    cfg.use_ffprobe = false;
    cfg.delete_empty_folders = true;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let item = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            network_name: Some("Apple TV+".to_string()),
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Good News About Hell".to_string()),
                    overview: None,
                    air_date: Some("2022-02-18".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(57),
                }],
            }],
            None,
        )
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: Some(tv_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let ep_id = rt.catalog.get_item(item.id).await.unwrap().seasons[0].episodes[0].id;
    let now = chrono::Utc::now().fixed_offset();
    rt.db
        .write_tx(|tx| {
            let tid = vt.summary.id.as_i64();
            let eid = ep_id.as_i64();
            Box::pin(async move {
                use marquee_db::entities::{media_file_episodes, media_files};
                use sea_orm::{ActiveModelTrait, Set};
                let mf1 = media_files::ActiveModel {
                    version_target_id: Set(tid),
                    relative_path: Set("Unsorted/Severance.S01E01.1080p.WEB-DL.mkv".to_string()),
                    size_bytes: Set(13),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_file_episodes::ActiveModel {
                    media_file_id: Set(mf1.id),
                    episode_id: Set(eid),
                }
                .insert(tx)
                .await?;
                media_files::ActiveModel {
                    version_target_id: Set(tid),
                    relative_path: Set("Behind.The.Scenes.Bonus.mkv".to_string()),
                    size_bytes: Set(11),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // Preview must rename the matched episode and leave the unmatched bonus file untouched.
    let preview = rt.importer.preview_organize(vt.summary.id).await.unwrap();
    let unmatched_prev = preview
        .iter()
        .find(|p| p.current_relative_path == "Behind.The.Scenes.Bonus.mkv")
        .expect("unmatched file in preview");
    assert!(!unmatched_prev.changed);
    assert_eq!(
        unmatched_prev.proposed_relative_path,
        "Behind.The.Scenes.Bonus.mkv"
    );

    let matched_prev = preview
        .iter()
        .find(|p| p.current_relative_path.contains("S01E01"))
        .expect("matched episode in preview");
    assert!(matched_prev.changed);
    assert!(matched_prev.proposed_relative_path.starts_with("Season 01/"));

    // Apply must move video + sidecars (.en.srt, .nfo), prune empty Unsorted/, and keep unmatched file in place.
    let report = rt.importer.apply_organize(vt.summary.id).await.unwrap();
    assert_eq!(report.renamed_count, 1);

    let new_video = show_dir.join(&matched_prev.proposed_relative_path);
    let new_stem = new_video.file_stem().unwrap().to_str().unwrap();
    let new_sub = new_video.parent().unwrap().join(format!("{new_stem}.en.srt"));
    let new_nfo = new_video.parent().unwrap().join(format!("{new_stem}.nfo"));
    assert!(new_video.exists(), "renamed video must exist at {}", new_video.display());
    assert!(new_sub.exists(), "renamed subtitle sidecar must exist at {}", new_sub.display());
    assert!(new_nfo.exists(), "renamed nfo sidecar must exist at {}", new_nfo.display());
    assert!(!old_dir.exists(), "old empty Unsorted/ dir should be pruned after sidecars moved");
    assert!(unmatched_file.exists(), "unmatched bonus file must remain untouched");
}

#[tokio::test]
async fn bulk_organize_preview_paginates_and_apply_coalesces_refreshes() {
    use marquee_core::{
        BulkOrganizeApplyRequest, BulkOrganizePreviewQuery, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
    };
    use marquee_db::entities::{media_files, outbox_events, version_targets};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    let (tmp, rt) = test_runtime().await;
    let root = tmp.path().join("movies");
    std::fs::create_dir_all(&root).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bulk Movies".to_string(),
            media_type: MediaType::Movie,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            default_tag_ids: vec![],
            monitor_on_scan: true,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    // Set simple deterministic movie naming format: "{Movie Title} ({Release Year})"
    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.movie_file_format = "{Movie Title} ({Release Year})".to_string();
    rt.importer.update_media_management_config(cfg).await.unwrap();

    // Create 3 movies: Alpha (needs rename), Beta (needs rename), Gamma (already clean)
    let specs = [
        ("Alpha", 2020, "alpha.messy.release.mkv"),
        ("Beta", 2021, "beta.messy.release.mkv"),
        ("Gamma", 2022, "Gamma (2022).mkv"),
    ];
    let mut target_ids = Vec::new();
    for (title, year, rel_file) in specs {
        let m = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: title.to_string(),
                year: Some(year),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(100),
                content_rating: None,
                original_language: Some("en".to_string()),
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                collection_id: None,
                external_ids: vec![],
                aliases: vec![],
                genres: vec![],
                synced_now: true,
            })
            .await
            .unwrap();
        let folder = format!("{title} ({year})");
        let dir = root.join(&folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(rel_file), b"video-data").unwrap();

        let vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: m.id,
                library_id: lib.id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: folder,
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();

        let tid = vt.summary.id.as_i64();
        let rel_owned = rel_file.to_string();
        let now = chrono::Utc::now().fixed_offset();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    media_files::ActiveModel {
                        version_target_id: Set(tid),
                        relative_path: Set(rel_owned),
                        size_bytes: Set(10),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let vt_row = version_targets::Entity::find_by_id(tid)
                        .one(tx)
                        .await?
                        .unwrap();
                    let mut am: version_targets::ActiveModel = vt_row.into();
                    am.file_count = Set(1);
                    am.total_size_bytes = Set(10);
                    am.update(tx).await?;
                    Ok::<(), marquee_core::CoreError>(())
                })
            })
            .await
            .unwrap();
        target_ids.push(vt.summary.id);
    }

    // 1. Server-side paginated bulk preview (only_changed = true, page_size = 1)
    let page1 = rt
        .importer
        .preview_organize_bulk(BulkOrganizePreviewQuery {
            library_id: Some(lib.id),
            only_changed: true,
            page: 1,
            page_size: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page1.total_targets_scanned, 3);
    assert_eq!(page1.targets_needing_rename, 2);
    assert_eq!(page1.files_to_rename, 2);
    assert_eq!(page1.clean_targets, 1);
    assert_eq!(page1.total, 2);
    assert!(page1.has_more);
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].title, "Alpha");
    assert_eq!(page1.items[0].items[0].proposed_relative_path, "Alpha (2020).mkv");

    let page2 = rt
        .importer
        .preview_organize_bulk(BulkOrganizePreviewQuery {
            library_id: Some(lib.id),
            only_changed: true,
            page: 2,
            page_size: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!page2.has_more);
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].title, "Beta");

    // 2. Bulk apply excluding Beta -> renames Alpha only, skips Gamma, coalesces media server refresh to 1 event
    let report = rt
        .importer
        .apply_organize_bulk(
            BulkOrganizeApplyRequest {
                library_id: Some(lib.id),
                exclude_target_ids: vec![target_ids[1]],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(report.total_targets, 2); // Alpha + Gamma (Beta excluded)
    assert_eq!(report.renamed_targets, 1);
    assert_eq!(report.renamed_files, 1);
    assert_eq!(report.failed_targets, 0);
    assert!(!report.cancelled);

    assert!(root.join("Alpha (2020)/Alpha (2020).mkv").exists());
    assert!(root.join("Beta (2021)/beta.messy.release.mkv").exists()); // excluded -> untouched
    assert!(root.join("Gamma (2022)/Gamma (2022).mkv").exists());

    let refresh_events = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(
        refresh_events.len(),
        1,
        "bulk organize should coalesce media server refreshes to 1 per touched root folder"
    );
}

#[tokio::test]
async fn scanner_protects_library_from_unmounted_nas_sentinels_io_errors_and_mass_prune() {
    let (tmp, rt) = test_runtime().await;
    let root = tmp.path().join("nas-movies");
    let recycle = root.join(".marquee-recycle");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&recycle).unwrap();

    // Enable unmonitor_deleted_media so any improper prune would also flip monitored=false.
    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.unmonitor_deleted_media = true;
    cfg.recycle_bin_path = Some(recycle.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "NAS Movies".to_string(),
            media_type: MediaType::Movie,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            default_tag_ids: vec![],
            monitor_on_scan: true,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    // Create 5 movies with existing scanned media_files in the NAS root folder.
    let mut target_ids = Vec::new();
    let mut folder_paths = Vec::new();
    for i in 1..=5 {
        let title = format!("Movie {i}");
        let year = 2020 + i;
        let folder = format!("{title} ({year})");
        let movie_dir = root.join(&folder);
        std::fs::create_dir_all(&movie_dir).unwrap();
        std::fs::write(
            movie_dir.join(format!("Movie.{i}.{year}.1080p.WEB-DL.mkv")),
            b"fake-video-content",
        )
        .unwrap();

        let item = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title,
                year: Some(year),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(100),
                content_rating: None,
                original_language: Some("en".to_string()),
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                collection_id: None,
                external_ids: vec![],
                aliases: vec![],
                genres: vec![],
                synced_now: true,
            })
            .await
            .unwrap();
        let vt = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib.id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: folder.clone(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();
        let scan = rt
            .scanner
            .scan_target(vt.summary.id, ScanOptions::default(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(scan.files_added, 1);
        target_ids.push(vt.summary.id);
        folder_paths.push(movie_dir);
    }

    // 1. Mass-prune circuit breaker: remove 4 of 5 movie folders (80% missing) while 1 remains.
    //    scan_library MUST trip the circuit breaker, emit a warning, prune 0 files, and keep all 5 monitored!
    for dir in &folder_paths[0..4] {
        std::fs::remove_dir_all(dir).unwrap();
    }
    let breaker_report = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        breaker_report.files_pruned, 0,
        "mass-prune circuit breaker must prevent pruning when >= 80% of targets disappear"
    );
    assert!(
        breaker_report
            .warnings
            .iter()
            .any(|w| w.contains("circuit breaker")),
        "expected circuit breaker warning, got {:?}",
        breaker_report.warnings
    );
    for &tid in &target_ids {
        let view = rt.targets.get_target(tid).await.unwrap();
        assert_eq!(view.files.len(), 1);
        assert!(view.summary.monitored, "target must remain monitored when breaker trips");
    }

    // 2. Unmounted root containing only OS/NAS sentinel entries + recycle bin:
    //    Remove the 5th movie folder too and add `lost+found`, `.DS_Store`, `@eaDir`, `#recycle`.
    //    Even a direct single `scan_target` must NOT prune or unmonitor!
    std::fs::remove_dir_all(&folder_paths[4]).unwrap();
    std::fs::create_dir_all(root.join("lost+found")).unwrap();
    std::fs::create_dir_all(root.join("@eaDir")).unwrap();
    std::fs::create_dir_all(root.join("#recycle")).unwrap();
    std::fs::write(root.join(".DS_Store"), b"sentinel").unwrap();
    std::fs::write(root.join(".keep"), b"").unwrap();

    let single_sentinel_scan = rt
        .scanner
        .scan_target(
            target_ids[4],
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        single_sentinel_scan.files_pruned, 0,
        "sentinel-only mountpoint must be treated as empty and never prune"
    );
    let t5 = rt.targets.get_target(target_ids[4]).await.unwrap();
    assert_eq!(t5.files.len(), 1);
    assert!(t5.summary.monitored);

    // 3. Restore all 5 folders, then delete only 1 of 5 (20% missing < 80%):
    //    Normal single-item deletion MUST prune cleanly.
    for (idx, dir) in folder_paths.iter().enumerate() {
        let i = idx + 1;
        let year = 2020 + i;
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join(format!("Movie.{i}.{year}.1080p.WEB-DL.mkv")),
            b"fake-video-content",
        )
        .unwrap();
    }
    std::fs::remove_dir_all(&folder_paths[0]).unwrap();

    let normal_report = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        normal_report.files_pruned, 1,
        "deleting 1 of 5 movies (20%) should prune normally without tripping circuit breaker"
    );
    assert_eq!(rt.targets.get_target(target_ids[0]).await.unwrap().files.len(), 0);
    assert_eq!(rt.targets.get_target(target_ids[1]).await.unwrap().files.len(), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn scanner_disables_pruning_on_directory_walk_error() {
    use std::os::unix::fs::PermissionsExt;

    // Skip if running as root (chmod 000 does not deny root).
    let is_root = std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .is_some_and(|s| s.trim() == "0");
    if is_root {
        return;
    }

    let (tmp, rt) = test_runtime().await;
    let root = tmp.path().join("tv-nas");
    let show_dir = root.join("Dark (2017)");
    let s1_dir = show_dir.join("Season 01");
    let s2_dir = show_dir.join("Season 02");
    std::fs::create_dir_all(&s1_dir).unwrap();
    std::fs::create_dir_all(&s2_dir).unwrap();
    std::fs::write(s1_dir.join("Dark.S01E01.1080p.WEB-DL.mkv"), b"s01e01-bytes").unwrap();
    std::fs::write(s2_dir.join("Dark.S02E01.1080p.WEB-DL.mkv"), b"s02e01-bytes").unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV NAS".to_string(),
            media_type: MediaType::Series,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_quality_profile_id: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            default_tag_ids: vec![],
            monitor_on_scan: true,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
        })
        .await
        .unwrap();

    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Dark".to_string(),
            year: Some(2017),
            overview: None,
            status: Some("ended".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("de".to_string()),
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Secrets".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Beginnings and Endings".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Dark (2017)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let initial = rt
        .scanner
        .scan_target(vt.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(initial.files_added, 2);

    // Make Season 02 unreadable (EACCES) so WalkDir encounters a directory walk error.
    std::fs::set_permissions(&s2_dir, std::fs::Permissions::from_mode(0o000)).unwrap();

    let lib_scan = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();

    // Restore permissions before assertions so tempdir cleanup succeeds even if assertions fail.
    std::fs::set_permissions(&s2_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        lib_scan.files_pruned, 0,
        "WalkDir permission/I/O error must disable pruning so Season 02 is NOT pruned"
    );
    assert!(
        lib_scan
            .warnings
            .iter()
            .any(|w| w.contains("directory walk error")),
        "expected directory walk warning in LibraryScanReport, got {:?}",
        lib_scan.warnings
    );
    let after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(after.files.len(), 2);
}

#[tokio::test]
async fn importer_blocks_symlinks_data_dir_system_paths_and_non_video_files() {
    let (tmp, rt) = test_runtime().await;
    let data_dir = tempfile::tempdir().unwrap();
    let movies_root = tmp.path().join("movies");
    let dl_dir = tmp.path().join("downloads");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();

    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Hardened Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let importer = rt.importer.clone().with_data_dir(data_dir.path().to_path_buf());

    // Disable block_no_video_torrents in HygienePolicy to prove non-video files are STILL rejected unconditionally.
    importer
        .update_hygiene_policy(marquee_domain::hygiene::HygienePolicy {
            blocked_extensions: vec![],
            block_no_video_torrents: false,
            ..marquee_domain::hygiene::HygienePolicy::default()
        })
        .await
        .unwrap();

    let txt_file = dl_dir.join("secrets.txt");
    std::fs::write(&txt_file, b"not-a-video").unwrap();
    let err_non_video = importer
        .import_file(ImportFileRequest {
            source_path: txt_file,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await;
    assert!(
        matches!(err_non_video, Err(CoreError::Validation { .. })),
        "non-video files must be rejected even when block_no_video_torrents is false"
    );

    // Reject importing a video file located inside Marquee's data_dir.
    let data_dir_video = data_dir.path().join("sneaky.mkv");
    std::fs::write(&data_dir_video, b"fake-video").unwrap();
    assert!(matches!(
        importer
            .import_file(ImportFileRequest {
                source_path: data_dir_video,
                version_target_id: vt.summary.id,
                episode_ids: vec![],
                mode: ImportMode::Copy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: None,
                protocol: None,
                indexer_name: None,
                download_client_name: None,
            })
            .await,
        Err(CoreError::Validation { .. })
    ));

    // Reject system path and relative path.
    for bad_path in [
        std::path::PathBuf::from("/etc/passwd"),
        std::path::PathBuf::from("relative/movie.mkv"),
    ] {
        assert!(matches!(
            importer
                .import_file(ImportFileRequest {
                    source_path: bad_path,
                    version_target_id: vt.summary.id,
                    episode_ids: vec![],
                    mode: ImportMode::Copy,
                    replace_existing: true,
                    tracked_download_id: None,
                    source_title: None,
                    protocol: None,
                    indexer_name: None,
                    download_client_name: None,
                })
                .await,
            Err(CoreError::Validation { .. })
        ));
    }

    // Reject intermediate ancestor symlink pointing to a valid video file.
    #[cfg(unix)]
    {
        let real_sub = dl_dir.join("real_sub");
        std::fs::create_dir_all(&real_sub).unwrap();
        let real_video = real_sub.join("Arrival.2016.1080p.mkv");
        std::fs::write(&real_video, b"fake-mkv-payload").unwrap();
        let link_sub = dl_dir.join("link_sub");
        std::os::unix::fs::symlink(&real_sub, &link_sub).unwrap();

        assert!(matches!(
            importer
                .import_file(ImportFileRequest {
                    source_path: link_sub.join("Arrival.2016.1080p.mkv"),
                    version_target_id: vt.summary.id,
                    episode_ids: vec![],
                    mode: ImportMode::Copy,
                    replace_existing: true,
                    tracked_download_id: None,
                    source_title: None,
                    protocol: None,
                    indexer_name: None,
                    download_client_name: None,
                })
                .await,
            Err(CoreError::Validation { .. })
        ));
    }
}

#[tokio::test]
async fn library_scan_respects_scan_label_mode_auto_library_name_and_default() {
    let (tmp, rt) = test_runtime().await;
    let cancel = CancellationToken::new();
    let opts = ScanOptions::default();

    // 1. Auto mode (default): resolution & edition labels on initial scan
    let auto_root = tmp.path().join("auto-movies");
    std::fs::create_dir_all(auto_root.join("Inception (2010)")).unwrap();
    std::fs::write(
        auto_root.join("Inception (2010)/Inception.2010.1080p.BluRay.x264.mkv"),
        b"fake-1080p",
    )
    .unwrap();
    std::fs::create_dir_all(auto_root.join("Dune (2021)")).unwrap();
    std::fs::write(
        auto_root.join("Dune (2021)/Dune.2021.2160p.UHD.BluRay.REMUX.mkv"),
        b"fake-4k",
    )
    .unwrap();
    std::fs::create_dir_all(auto_root.join("Blade Runner (1982) {edition-Final Cut}")).unwrap();
    std::fs::write(
        auto_root.join(
            "Blade Runner (1982) {edition-Final Cut}/Blade.Runner.1982.Final.Cut.2160p.mkv",
        ),
        b"fake-edition",
    )
    .unwrap();

    let lib_auto = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Mixed Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![auto_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create auto library");

    rt.scanner
        .scan_library(lib_auto.id, opts, cancel.clone())
        .await
        .expect("scan auto library");

    let auto_browse = rt
        .read_models
        .browse(marquee_core::LibraryBrowseQuery {
            library_id: Some(lib_auto.id),
            ..Default::default()
        })
        .await
        .expect("browse auto library");
    assert_eq!(auto_browse.total, 3);
    let label_for = |title_substr: &str| {
        auto_browse
            .items
            .iter()
            .find(|c| c.title.contains(title_substr))
            .map(|c| c.label.clone())
            .unwrap()
    };
    assert_eq!(label_for("Inception"), "1080p");
    assert_eq!(label_for("Dune"), "4K");
    assert_eq!(label_for("Blade Runner"), "Final Cut");

    // 2. LibraryName mode: theatrical single-version gets library name
    let libname_root = tmp.path().join("4k-movies");
    std::fs::create_dir_all(libname_root.join("Arrival (2016)")).unwrap();
    std::fs::write(
        libname_root.join("Arrival (2016)/Arrival.2016.2160p.mkv"),
        b"fake-4k",
    )
    .unwrap();
    let lib_named = rt
        .libraries
        .create(CreateLibraryInput {
            name: "4K Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::LibraryName,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![libname_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create named library");

    rt.scanner
        .scan_library(lib_named.id, opts, cancel.clone())
        .await
        .expect("scan named library");

    let named_browse = rt
        .read_models
        .browse(marquee_core::LibraryBrowseQuery {
            library_id: Some(lib_named.id),
            ..Default::default()
        })
        .await
        .expect("browse named library");
    assert_eq!(named_browse.total, 1);
    assert_eq!(named_browse.items[0].label, "4K Movies");

    // 3. Default mode: single-version theatrical stays "Default"
    let default_root = tmp.path().join("default-movies");
    std::fs::create_dir_all(default_root.join("Interstellar (2014)")).unwrap();
    std::fs::write(
        default_root.join("Interstellar (2014)/Interstellar.2014.1080p.mkv"),
        b"fake-1080p",
    )
    .unwrap();
    let lib_default = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Standard Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Default,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![default_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create default library");

    rt.scanner
        .scan_library(lib_default.id, opts, cancel.clone())
        .await
        .expect("scan default library");

    let default_browse = rt
        .read_models
        .browse(marquee_core::LibraryBrowseQuery {
            library_id: Some(lib_default.id),
            ..Default::default()
        })
        .await
        .expect("browse default library");
    assert_eq!(default_browse.total, 1);
    assert_eq!(default_browse.items[0].label, "Default");

    // 4. Custom mode: requires non-empty custom label, stamps discovered titles with it
    let invalid_custom = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Invalid Custom".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Custom,
            scan_custom_label: Some("   ".to_string()),
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await;
    assert!(matches!(invalid_custom, Err(CoreError::Validation { .. })));

    let custom_root = tmp.path().join("custom-movies");
    std::fs::create_dir_all(custom_root.join("The Matrix (1999)")).unwrap();
    std::fs::write(
        custom_root.join("The Matrix (1999)/The.Matrix.1999.1080p.mkv"),
        b"fake-1080p",
    )
    .unwrap();
    std::fs::create_dir_all(custom_root.join("Aliens (1986) {edition-Director's Cut}")).unwrap();
    std::fs::write(
        custom_root.join("Aliens (1986) {edition-Director's Cut}/Aliens.1986.1080p.mkv"),
        b"fake-edition",
    )
    .unwrap();

    let lib_custom = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Legacy Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Custom,
            scan_custom_label: Some("  Old Movies  ".to_string()),
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![custom_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create custom library");
    assert_eq!(lib_custom.scan_custom_label.as_deref(), Some("Old Movies"));

    rt.scanner
        .scan_library(lib_custom.id, opts, cancel)
        .await
        .expect("scan custom library");

    let custom_browse = rt
        .read_models
        .browse(marquee_core::LibraryBrowseQuery {
            library_id: Some(lib_custom.id),
            ..Default::default()
        })
        .await
        .expect("browse custom library");
    assert_eq!(custom_browse.total, 2);
    let custom_label_for = |title_substr: &str| {
        custom_browse
            .items
            .iter()
            .find(|c| c.title.contains(title_substr))
            .map(|c| c.label.clone())
            .unwrap()
    };
    assert_eq!(custom_label_for("Matrix"), "Old Movies");
    assert_eq!(custom_label_for("Aliens"), "Old Movies (Director's Cut)");
}




