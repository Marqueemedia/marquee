//! Library scan, nested-root isolation, NAS/prune safety guards, label modes, and item rescan tests.

use super::*;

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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("HDR".to_string()),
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
            default_label: None,
            language: "any".to_string(),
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
            default_label: None,
            language: "any".to_string(),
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
            default_label: None,
            language: "any".to_string(),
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
            default_daily_quality_profile_id: None,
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
                ..Default::default()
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
            // Seed legacy nested root directly below so scanner defense-in-depth stays covered
            // even though LibraryService blocks creating overlapping root folders.
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let lib_b_id = lib_b.id.as_i64();
    let parent_root_str = parent_root.to_string_lossy().to_string();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                use marquee_db::entities::root_folders;
                use sea_orm::{ActiveModelTrait, Set};
                let model = root_folders::ActiveModel {
                    library_id: Set(lib_b_id),
                    path: Set(parent_root_str),
                    is_default: Set(true),
                    created_at: Set(chrono::Utc::now().fixed_offset()),
                    ..Default::default()
                };
                model.insert(tx).await?;
                Ok::<_, marquee_core::CoreError>(())
            })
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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

#[tokio::test]
async fn scan_library_attaches_default_tags_filters_extras_handles_multipart_and_sequels() {
    use marquee_db::entities::{media_files, version_target_tags, version_targets};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("movies");
    // 1. Movie with inline Plex/Jellyfin extras + sample file (must yield 1 target, 1 file)
    let extras_dir = root.join("Inception (2010)");
    std::fs::create_dir_all(&extras_dir).unwrap();
    std::fs::write(extras_dir.join("Inception (2010).mkv"), b"main-movie").unwrap();
    std::fs::write(extras_dir.join("Inception (2010)-trailer.mkv"), b"trailer").unwrap();
    std::fs::write(extras_dir.join("Inception (2010) - featurette.mkv"), b"feat").unwrap();
    std::fs::write(extras_dir.join("inception-sample.mkv"), b"sample").unwrap();

    // 2. Genuine CD1/CD2 multi-part movie (must yield 1 target, 2 files with part_number 1 & 2)
    let lotr_dir = root.join("Lord of the Rings (2001)");
    std::fs::create_dir_all(&lotr_dir).unwrap();
    std::fs::write(lotr_dir.join("Lord of the Rings (2001) - CD1.mkv"), b"cd1").unwrap();
    std::fs::write(lotr_dir.join("Lord of the Rings (2001) - CD2.mkv"), b"cd2").unwrap();

    // 3. Distinct sequels in a shared collection folder (must yield 2 separate targets, part_number = None)
    let dune_dir = root.join("Dune Collection");
    std::fs::create_dir_all(&dune_dir).unwrap();
    std::fs::write(dune_dir.join("Dune Part 1 (2021).mkv"), b"dune1").unwrap();
    std::fs::write(dune_dir.join("Dune Part 2 (2024).mkv"), b"dune2").unwrap();

    let (_dir, rt) = test_runtime().await;
    let tag = rt.tags.create("scanned-default").await.expect("create tag");

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Audit Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![tag.id],
        })
        .await
        .expect("create library");

    let report = rt
        .scanner
        .scan_library(
            lib.id,
            ScanOptions {
                force_reprobe: false,
                prune_missing: true,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .expect("scan library");

    assert_eq!(report.items_discovered, 4, "expected Inception, LOTR, Dune 1, Dune 2");
    assert_eq!(report.files_added, 5, "expected 1+2+1+1 files (extras/samples ignored)");

    let all_targets = version_targets::Entity::find()
        .filter(version_targets::Column::LibraryId.eq(lib.id.as_i64()))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(all_targets.len(), 4);

    // Every discovered target must inherit the library's default tag.
    for t in &all_targets {
        let attached: Vec<version_target_tags::Model> = version_target_tags::Entity::find()
            .filter(version_target_tags::Column::VersionTargetId.eq(t.id))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert!(
            attached.iter().any(|tg| tg.tag_id == tag.id.as_i64()),
            "target '{}' missing library default tag",
            t.folder_path
        );
    }

    // LOTR multi-part target must record part_number 1 & 2.
    let lotr_target = all_targets
        .iter()
        .find(|t| t.folder_path == "Lord of the Rings (2001)")
        .unwrap();
    let lotr_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(lotr_target.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    let mut parts: Vec<Option<i32>> = lotr_files.iter().map(|f| f.part_number).collect();
    parts.sort();
    assert_eq!(parts, vec![Some(1), Some(2)]);

    // Single-file sequel Dune Part 2 must NOT set part_number.
    let dune2_target = all_targets
        .iter()
        .find(|t| t.folder_path.contains("Dune Part 2"))
        .unwrap();
    let dune2_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(dune2_target.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(dune2_files.len(), 1);
    assert_eq!(dune2_files[0].part_number, None);

    // Inception must only have its main movie file.
    let inc_target = all_targets
        .iter()
        .find(|t| t.folder_path == "Inception (2010)")
        .unwrap();
    let inc_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(inc_target.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(inc_files.len(), 1);
    assert_eq!(inc_files[0].relative_path, "Inception (2010).mkv");
}

#[tokio::test]
async fn library_scan_all_job_completes_across_multiple_libraries() {
    let tmp = tempfile::tempdir().unwrap();
    let root_a = tmp.path().join("lib-a");
    let root_b = tmp.path().join("lib-b");
    std::fs::create_dir_all(root_a.join("Movie A (2020)")).unwrap();
    std::fs::write(root_a.join("Movie A (2020)/Movie A (2020).mkv"), b"a").unwrap();
    std::fs::create_dir_all(root_b.join("Movie B (2021)")).unwrap();
    std::fs::write(root_b.join("Movie B (2021)/Movie B (2021).mkv"), b"b").unwrap();

    let (_dir, rt) = test_runtime().await;
    for (name, path) in [("Lib A", root_a), ("Lib B", root_b)] {
        rt.libraries
            .create(CreateLibraryInput {
                name: name.to_string(),
                media_type: MediaType::Movie,
                default_quality_profile_id: None,
                default_daily_quality_profile_id: None,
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
                root_folders: vec![path.to_string_lossy().to_string()],
                default_tag_ids: vec![],
            })
            .await
            .unwrap();
    }

    let enqueued = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_LIBRARY_SCAN_ALL.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("test-scan-all".to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let final_job = loop {
        let j = rt.jobs.get(enqueued.job_id).await.unwrap();
        if !matches!(j.state, JobState::Queued | JobState::Running) {
            break j;
        }
        assert!(tokio::time::Instant::now() < deadline, "library_scan_all timed out");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };

    assert_eq!(
        final_job.state,
        JobState::Succeeded,
        "error: {:?}",
        final_job.error_message
    );
    assert_eq!(final_job.progress_total, 2_000);
    assert_eq!(final_job.progress_current, 2_000);
}

#[tokio::test]
async fn wave9c_tvdb_only_exclusion_does_not_disable_exclusions_and_relative_path_cap() {
    use marquee_core::AddImportExclusionInput;

    let (dir, rt) = test_runtime().await;
    let anime_root = dir.path().join("anime");
    std::fs::create_dir_all(&anime_root).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Anime".to_string(),
            media_type: MediaType::Anime,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
            root_folders: vec![anime_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Seed a TVDB-only exclusion (`tmdb_id IS NULL`) under "series" AND a TMDB exclusion.
    rt.targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Series,
            tmdb_id: None,
            tvdb_id: Some(55_555),
            title: "TVDB Excluded Series".to_string(),
            year: Some(2020),
        })
        .await
        .unwrap();
    rt.targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Series,
            tmdb_id: Some(66_666),
            tvdb_id: None,
            title: "TMDB Excluded Series".to_string(),
            year: Some(2021),
        })
        .await
        .unwrap();

    // Scanning the anime library with nullable `tmdb_id` rows must succeed cleanly.
    let report = rt
        .scanner
        .scan_library(lib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(report.library_id, lib.id);

    // Long relative path (> 512 chars) inside a movie target must be skipped without aborting.
    let movies_root = dir.path().join("movies");
    let show_dir = movies_root.join("LongPath Movie (2024)");
    let nested = show_dir.join("a".repeat(200)).join("b".repeat(200));
    if std::fs::create_dir_all(&nested).is_ok() {
        let long_file = nested.join(format!("{}.mkv", "c".repeat(150)));
        let _ = std::fs::write(&long_file, b"video-data");
    }
    let mlib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let mreport = rt
        .scanner
        .scan_library(mlib.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(mreport.files_added, 0);
}

#[tokio::test]
async fn scan_library_auto_mode_uses_profile_default_label_and_refines_best_match() {
    let tmp = tempfile::tempdir().unwrap();
    let (_dir, rt) = test_runtime().await;

    let mut tiers_1080 = marquee_domain::quality::default_all_tiers(false);
    for t in &mut tiers_1080 {
        if matches!(t.name.as_str(), "WEBDL-1080p" | "WEBRip-1080p") {
            t.allowed = true;
        }
    }
    let prof_1080 = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: Some("1080p Stream".to_string()),
            name: "Auto Scan 1080p".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers_1080,
            format_scores: std::collections::BTreeMap::new(),
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig::default()),
        })
        .await
        .unwrap();

    let mut tiers_4k = marquee_domain::quality::default_all_tiers(false);
    for t in &mut tiers_4k {
        if matches!(t.name.as_str(), "Remux-2160p" | "Bluray-2160p") {
            t.allowed = true;
        }
    }
    let prof_4k = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: Some("4K Remux".to_string()),
            name: "Auto Scan 4K".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: tiers_4k,
            format_scores: std::collections::BTreeMap::new(),
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig {
                include_remux: true,
                ..marquee_domain::quality::SimpleProfileConfig::default()
            }),
        })
        .await
        .unwrap();

    // 1. LibraryDefault + Auto mode: uses profile.default_label, edition still leads
    let lib_def_root = tmp.path().join("lib-default");
    std::fs::create_dir_all(lib_def_root.join("Heat (1995)")).unwrap();
    std::fs::write(
        lib_def_root.join("Heat (1995)/Heat.1995.1080p.WEB-DL.mkv"),
        b"fake-heat",
    )
    .unwrap();
    std::fs::create_dir_all(lib_def_root.join("Aliens (1986) {edition-Special Edition}")).unwrap();
    std::fs::write(
        lib_def_root.join("Aliens (1986) {edition-Special Edition}/Aliens.1986.1080p.WEB-DL.mkv"),
        b"fake-aliens",
    )
    .unwrap();
    let lib_def = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Default Label Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(prof_1080.id),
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
            root_folders: vec![lib_def_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    rt.scanner
        .scan_library(lib_def.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    let def_targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter {
                library_id: Some(lib_def.id),
                ..Default::default()
            },
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    let heat_t = def_targets.items.iter().find(|t| t.folder_path.contains("Heat")).unwrap();
    let aliens_t = def_targets.items.iter().find(|t| t.folder_path.contains("Aliens")).unwrap();
    assert_eq!(heat_t.label, "1080p Stream");
    assert_eq!(aliens_t.label, "Special Edition");

    // 2. BestMatch + Auto mode: refines label to match the newly assigned BestMatch profile
    let bm_root = tmp.path().join("best-match");
    std::fs::create_dir_all(bm_root.join("Dune (2021)")).unwrap();
    std::fs::write(
        bm_root.join("Dune (2021)/Dune.2021.2160p.UHD.BluRay.REMUX.TrueHD.Atmos-FraMeSToR.mkv"),
        vec![0u8; 4096],
    )
    .unwrap();
    let lib_bm = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Best Match Label Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::BestMatch,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![bm_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    rt.scanner
        .scan_library(lib_bm.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    let bm_targets = rt
        .targets
        .list_targets(
            marquee_core::TargetListFilter {
                library_id: Some(lib_bm.id),
                ..Default::default()
            },
            marquee_core::PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(bm_targets.items.len(), 1);
    assert_eq!(bm_targets.items[0].quality_profile_id, Some(prof_4k.id));
    assert_eq!(bm_targets.items[0].label, "4K Remux");
}

#[tokio::test]
async fn stem_swap_reconciliation_preserves_movie_id_provenance_and_subtitle_fks() {
    use marquee_db::entities::{media_files, media_subtitles, outbox_events, subtitle_blocklist};
    use sea_orm::{ActiveModelTrait, Set};

    let (dir, rt) = test_runtime().await;
    let (movie_prof, _tv_prof) = create_movie_and_tv_profiles(&rt).await;
    let movies_root = dir.path().join("movies");
    let movie_dir = movies_root.join("Inception (2010)");
    std::fs::create_dir_all(&movie_dir).unwrap();
    let orig_name = "Inception.2010.1080p.BluRay.x264.PROPER-NTb.mp4";
    std::fs::write(movie_dir.join(orig_name), vec![1u8; 4096]).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Stem Swap".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            default_daily_quality_profile_id: None,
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

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Inception".to_string(),
            year: Some(2010),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(148),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "27205".into())],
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
            label: "1080p".to_string(),
            folder_path: "Inception (2010)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("IMAX".to_string()),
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

    let first_scan = rt
        .scanner
        .scan_target(
            target.summary.id,
            ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(first_scan.files_added, 1);

    let orig_file = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(target.summary.id.as_i64()))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let orig_id = orig_file.id;
    let orig_discovered_at = orig_file.discovered_at;

    // Seed indexer_flags_json, media_subtitles, and subtitle_blocklist rows referencing orig_id.
    rt.db
        .write_tx_retry(|tx| {
            let orig_file = orig_file.clone();
            Box::pin(async move {
                let mut am: media_files::ActiveModel = orig_file.into();
                am.indexer_flags_json = Set(Some(r#"["freeleech","internal"]"#.to_string()));
                am.update(tx).await?;
                let now = chrono::Utc::now().fixed_offset();
                media_subtitles::ActiveModel {
                    media_file_id: Set(orig_id),
                    source: Set("provider".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some("Inception.2010.1080p.BluRay.x264.PROPER-NTb.en.srt".to_string())),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("opensubtitles".to_string())),
                    provider_sub_id: Set(Some("sub-123".to_string())),
                    match_score: Set(Some(92)),
                    is_upgradeable: Set(false),
                    timing_synced: Set(true),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                subtitle_blocklist::ActiveModel {
                    media_file_id: Set(orig_id),
                    provider_type: Set("opensubtitles".to_string()),
                    provider_sub_id: Set("bad-sub-1".to_string()),
                    language: Set("en".to_string()),
                    reason: Set(Some("out of sync".to_string())),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // External transcoder swaps .mp4 -> .mkv (same stem, smaller size).
    let swapped_name = "Inception.2010.1080p.BluRay.x264.PROPER-NTb.mkv";
    std::fs::remove_file(movie_dir.join(orig_name)).unwrap();
    std::fs::write(movie_dir.join(swapped_name), vec![2u8; 2048]).unwrap();

    let swap_scan = rt
        .scanner
        .scan_target(
            target.summary.id,
            ScanOptions {
                force_reprobe: true,
                prune_missing: true,
                refresh_media_servers: true,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(swap_scan.files_added, 0);
    assert_eq!(swap_scan.files_pruned, 0);
    assert_eq!(swap_scan.files_updated, 1);
    assert_eq!(swap_scan.files_reconciled, 1);

    let after_file = media_files::Entity::find_by_id(orig_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("media_files.id must be preserved across stem-swap");
    assert_eq!(after_file.relative_path, swapped_name);
    assert_eq!(after_file.size_bytes, 2048);
    assert_eq!(after_file.original_filename.as_deref(), Some(orig_name));
    assert_eq!(after_file.quality_source.as_deref(), Some("BluRay"));
    assert_eq!(after_file.release_group.as_deref(), Some("NTb"));
    assert_eq!(after_file.edition.as_deref(), Some("IMAX"));
    assert_eq!(after_file.revision.as_deref(), Some("PROPER"));
    assert_eq!(
        after_file.indexer_flags_json.as_deref(),
        Some(r#"["freeleech","internal"]"#)
    );
    assert_eq!(after_file.discovered_at, orig_discovered_at);

    let sub = media_subtitles::Entity::find()
        .filter(media_subtitles::Column::MediaFileId.eq(orig_id))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("media_subtitles FK must stay intact");
    assert_eq!(sub.source, "provider");
    assert!(sub.timing_synced);

    let bl = subtitle_blocklist::Entity::find()
        .filter(subtitle_blocklist::Column::MediaFileId.eq(orig_id))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("subtitle_blocklist FK must stay intact");
    assert_eq!(bl.provider_sub_id, "bad-sub-1");

    let refresh_event = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(marquee_core::OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("refresh_media_servers: true must enqueue media_server.refresh_path");
    assert!(refresh_event.payload_json.contains("\"rename\""));
}

#[tokio::test]
async fn stem_swap_series_codec_rename_shared_folder_isolation_and_standalone_movie() {
    use marquee_db::entities::{
        media_file_episodes, media_files, media_subtitles, version_targets,
    };
    use sea_orm::{ActiveModelTrait, PaginatorTrait, Set};

    let (dir, rt) = test_runtime().await;
    let (movie_prof, tv_prof) = create_movie_and_tv_profiles(&rt).await;

    // 1. Series episode .avi -> .mkv and codec-tag rename (x264.mp4 -> x265.mkv).
    let tv_root = dir.path().join("tv");
    let show_dir = tv_root.join("Show");
    let s1_dir = show_dir.join("Season 01");
    std::fs::create_dir_all(&s1_dir).unwrap();
    let ep1_orig = "Show.S01E01.720p.WEB-DL.x264-GRP.mp4";
    let ep2_orig = "Show.S01E02.720p.HDTV-GRP.avi";
    std::fs::write(s1_dir.join(ep1_orig), vec![1u8; 4096]).unwrap();
    std::fs::write(s1_dir.join(ep2_orig), vec![1u8; 4096]).unwrap();

    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Stem Swap".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof),
            default_daily_quality_profile_id: None,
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
    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Show".to_string(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "99111".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            series.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let tv_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Show".to_string(),
            quality_profile_id: Some(tv_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let tv_scan1 = rt
        .scanner
        .scan_target(tv_target.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(tv_scan1.files_added, 2);

    let tv_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(tv_target.summary.id.as_i64()))
        .order_by_asc(media_files::Column::RelativePath)
        .all(rt.db.read().conn())
        .await
        .unwrap();
    let ep1_id = tv_files[0].id;
    let ep2_id = tv_files[1].id;
    let now = chrono::Utc::now().fixed_offset();
    rt.db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                media_subtitles::ActiveModel {
                    media_file_id: Set(ep1_id),
                    source: Set("provider".to_string()),
                    stream_index: Set(None),
                    relative_path: Set(Some("Season 01/Show.S01E01.720p.WEB-DL.x264-GRP.en.srt".to_string())),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("subdl".to_string())),
                    provider_sub_id: Set(Some("s1".to_string())),
                    match_score: Set(Some(88)),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    let ep1_swapped = "Show.S01E01.720p.WEB-DL.x265-GRP.mkv";
    let ep2_swapped = "Show.S01E02.720p.HDTV-GRP.mkv";
    std::fs::remove_file(s1_dir.join(ep1_orig)).unwrap();
    std::fs::write(s1_dir.join(ep1_swapped), vec![2u8; 2048]).unwrap();
    std::fs::remove_file(s1_dir.join(ep2_orig)).unwrap();
    std::fs::write(s1_dir.join(ep2_swapped), vec![2u8; 2048]).unwrap();

    let tv_scan2 = rt
        .scanner
        .scan_target(tv_target.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(tv_scan2.files_added, 0);
    assert_eq!(tv_scan2.files_pruned, 0);
    assert_eq!(tv_scan2.files_reconciled, 2);

    let ep1_after = media_files::Entity::find_by_id(ep1_id).one(rt.db.read().conn()).await.unwrap().unwrap();
    assert_eq!(ep1_after.relative_path, format!("Season 01/{ep1_swapped}"));
    assert_eq!(ep1_after.original_filename.as_deref(), Some(ep1_orig));
    assert_eq!(ep1_after.quality_source.as_deref(), Some("WEB-DL"));
    assert_eq!(ep1_after.release_group.as_deref(), Some("GRP"));
    let ep2_after = media_files::Entity::find_by_id(ep2_id).one(rt.db.read().conn()).await.unwrap().unwrap();
    assert_eq!(ep2_after.relative_path, format!("Season 01/{ep2_swapped}"));
    assert_eq!(
        media_file_episodes::Entity::find()
            .filter(media_file_episodes::Column::MediaFileId.eq(ep1_id))
            .count(rt.db.read().conn())
            .await
            .unwrap(),
        1
    );
    assert!(
        media_subtitles::Entity::find()
            .filter(media_subtitles::Column::MediaFileId.eq(ep1_id))
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_some()
    );

    // 2. Shared-folder multi-version isolation: Target B scanning before Target A must NOT steal A's .mkv.
    let movies_root = dir.path().join("movies");
    let shared_dir = movies_root.join("SharedMovie (2023)");
    std::fs::create_dir_all(&shared_dir).unwrap();
    let file_a = "SharedMovie.2023.1080p.BluRay-A.mp4";
    let file_b = "SharedMovie.2023.2160p.BluRay-B.mkv";
    std::fs::write(shared_dir.join(file_a), vec![1u8; 4096]).unwrap();
    std::fs::write(shared_dir.join(file_b), vec![1u8; 8192]).unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Shared".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            default_daily_quality_profile_id: None,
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
    let m_shared = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "SharedMovie".to_string(),
            year: Some(2023),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "88222".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt_a = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m_shared.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "SharedMovie (2023)".to_string(),
            quality_profile_id: Some(movie_prof),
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
    let vt_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m_shared.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "4K".to_string(),
            folder_path: "SharedMovie (2023)".to_string(),
            quality_profile_id: Some(movie_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("4K Remaster".to_string()),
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
    let vt_a_id = vt_a.summary.id.as_i64();
    let vt_b_id = vt_b.summary.id.as_i64();
    let mf_a = rt
        .db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                let mf_a = media_files::ActiveModel {
                    version_target_id: Set(vt_a_id),
                    relative_path: Set(file_a.to_string()),
                    size_bytes: Set(4096),
                    quality_source: Set(Some("BluRay".to_string())),
                    release_group: Set(Some("A".to_string())),
                    original_filename: Set(Some(file_a.to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let _mf_b = media_files::ActiveModel {
                    version_target_id: Set(vt_b_id),
                    relative_path: Set(file_b.to_string()),
                    size_bytes: Set(8192),
                    quality_source: Set(Some("BluRay".to_string())),
                    release_group: Set(Some("B".to_string())),
                    original_filename: Set(Some(file_b.to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>(mf_a)
            })
        })
        .await
        .unwrap();

    // Swap A's .mp4 -> .mkv and scan B first.
    let file_a_swapped = "SharedMovie.2023.1080p.BluRay-A.mkv";
    std::fs::remove_file(shared_dir.join(file_a)).unwrap();
    std::fs::write(shared_dir.join(file_a_swapped), vec![2u8; 2048]).unwrap();

    let b_scan = rt
        .scanner
        .scan_target(vt_b.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(b_scan.files_added, 0, "Target B must not steal Target A's swapped .mkv");
    let a_scan = rt
        .scanner
        .scan_target(vt_a.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(a_scan.files_reconciled, 1);
    assert_eq!(
        media_files::Entity::find_by_id(mf_a.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .relative_path,
        file_a_swapped
    );

    // 3. Standalone-file movie target `.mp4` -> `.mkv`.
    let standalone_orig = "SoloMovie (2022).mp4";
    let standalone_swapped = "SoloMovie (2022).mkv";
    std::fs::write(movies_root.join(standalone_orig), vec![1u8; 4096]).unwrap();
    let m_solo = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "SoloMovie".to_string(),
            year: Some(2022),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(95),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "88333".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt_solo = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m_solo.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Solo".to_string(),
            folder_path: standalone_orig.to_string(),
            quality_profile_id: Some(movie_prof),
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
    rt.scanner
        .scan_target(vt_solo.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    let solo_file = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(vt_solo.summary.id.as_i64()))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(movies_root.join(standalone_orig)).unwrap();
    std::fs::write(movies_root.join(standalone_swapped), vec![2u8; 2048]).unwrap();

    // Resolver finds the swapped standalone target before scan updates folder_path.
    let resolved_solo = rt
        .scanner
        .resolve_path_for_rescan(&movies_root.join(standalone_swapped).to_string_lossy())
        .await
        .unwrap();
    assert_eq!(resolved_solo.primary_target_id, vt_solo.summary.id);

    let solo_scan = rt
        .scanner
        .scan_target(vt_solo.summary.id, ScanOptions::default(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(solo_scan.files_reconciled, 1);
    assert_eq!(solo_scan.files_pruned, 0);
    let solo_vt_after = version_targets::Entity::find_by_id(vt_solo.summary.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(solo_vt_after.folder_path, standalone_swapped);
    let solo_file_after = media_files::Entity::find_by_id(solo_file.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(solo_file_after.relative_path, standalone_swapped);
}

#[tokio::test]
async fn path_rescan_resolver_confinement_and_disambiguation() {
    let (dir, rt) = test_runtime().await;
    let (movie_prof, _tv_prof) = create_movie_and_tv_profiles(&rt).await;
    let movies_root = dir.path().join("movies");
    let outside_root = dir.path().join("outside");
    let recycle_bin = dir.path().join("recycle");
    std::fs::create_dir_all(movies_root.join("Film (2024)")).unwrap();
    std::fs::create_dir_all(movies_root.join("Untracked")).unwrap();
    std::fs::create_dir_all(&outside_root).unwrap();
    std::fs::create_dir_all(&recycle_bin).unwrap();
    std::fs::write(outside_root.join("secret.mkv"), vec![0u8; 64]).unwrap();
    std::fs::write(movies_root.join("Film (2024)/Film.2024.1080p.mp4"), vec![0u8; 64]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside_root.join("secret.mkv"),
        movies_root.join("Film (2024)/link.mkv"),
    )
    .unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_bin.to_string_lossy().to_string());
    cfg.recycle_bin_cleanup_days = 7;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Resolve".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_prof),
            default_daily_quality_profile_id: None,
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
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Film".to_string(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(90),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "77701".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "Film (2024)".to_string(),
            quality_profile_id: Some(movie_prof),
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

    // Valid file & swapped extension inside tracked folder
    let r_exact = rt
        .scanner
        .resolve_path_for_rescan(
            &movies_root.join("Film (2024)/Film.2024.1080p.mp4").to_string_lossy(),
        )
        .await
        .unwrap();
    assert_eq!(r_exact.primary_target_id, vt.summary.id);
    let r_sub = rt
        .scanner
        .resolve_path_for_rescan(
            &movies_root.join("Film (2024)/Season 01/Film.2024.1080p.mkv").to_string_lossy(),
        )
        .await
        .unwrap();
    assert_eq!(r_sub.primary_target_id, vt.summary.id);

    // Outside root -> Forbidden
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&outside_root.join("secret.mkv").to_string_lossy())
            .await,
        Err(CoreError::Forbidden(_))
    ));
    // Traversal -> Validation
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&format!("{}/../outside/secret.mkv", movies_root.display()))
            .await,
        Err(CoreError::Validation { .. })
    ));
    // Root folder itself -> Validation
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&movies_root.to_string_lossy())
            .await,
        Err(CoreError::Validation { .. })
    ));
    // Disjoint recycle bin (outside configured root folders) -> Forbidden
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&recycle_bin.join("deleted.mkv").to_string_lossy())
            .await,
        Err(CoreError::Forbidden(_))
    ));
    // Symlink inside root -> Validation
    #[cfg(unix)]
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&movies_root.join("Film (2024)/link.mkv").to_string_lossy())
            .await,
        Err(CoreError::Validation { .. })
    ));
    // Untracked path inside root -> NotFound
    assert!(matches!(
        rt.scanner
            .resolve_path_for_rescan(&movies_root.join("Untracked/foo.mkv").to_string_lossy())
            .await,
        Err(CoreError::NotFound(_))
    ));
}
