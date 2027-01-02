//! File import, hardlink/sidecar handling, recycle bin, Read-Only/symlink guards, and organize/rename tests.

use super::*;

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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("Final Cut".to_string()),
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
    assert_eq!(res2.recycled_paths.len(), 2);
    assert!(res2.recycled_paths.iter().all(|p| p.exists()));
    assert!(
        res2.recycled_paths
            .iter()
            .any(|p| p.to_string_lossy().ends_with(".mkv"))
    );
    assert!(
        res2.recycled_paths
            .iter()
            .any(|p| p.to_string_lossy().ends_with(".en.srt"))
    );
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
            default_daily_quality_profile_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
            default_daily_quality_profile_id: None,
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
            default_daily_quality_profile_id: None,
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
async fn organize_preview_uses_tmdb_original_title_alias_and_falls_back_to_title() {
    use marquee_db::entities::media_files;
    use sea_orm::{ActiveModelTrait, Set};

    let (tmp, rt) = test_runtime().await;
    let movies_root = tmp.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();

    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies OriginalTitle".to_string(),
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
    let rf_id = lib.root_folders[0].id;

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.movie_folder_format = "{Movie Title} ({Release Year})".to_string();
    cfg.movie_file_format = "{Movie OriginalTitle} ({Release Year})".to_string();
    rt.importer
        .update_media_management_config(cfg)
        .await
        .unwrap();

    // Movie 1: has TMDB alias matching original_language = "ja".
    let spirited = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(125),
            content_rating: None,
            original_language: Some("ja".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![],
            aliases: vec![marquee_core::UpsertAliasInput {
                alias: "Sen to Chihiro no Kamikakushi".to_string(),
                language: Some("ja".to_string()),
                source: "tmdb".to_string(),
            }],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt_spirited = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: spirited.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Spirited Away (2001)".to_string(),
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

    // Movie 2: no matching TMDB original-language alias -> falls back to localized title.
    let arrival = rt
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
            aliases: vec![marquee_core::UpsertAliasInput {
                alias: "Premier Contact".to_string(),
                language: Some("fr".to_string()),
                source: "tmdb".to_string(),
            }],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt_arrival = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: arrival.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Arrival (2016)".to_string(),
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

    let now = chrono::Utc::now().fixed_offset();
    for (tid, folder, file) in [
        (vt_spirited.summary.id.as_i64(), "Spirited Away (2001)", "old.mkv"),
        (vt_arrival.summary.id.as_i64(), "Arrival (2016)", "old.mkv"),
    ] {
        let dir = movies_root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), b"dummy").unwrap();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    media_files::ActiveModel {
                        version_target_id: Set(tid),
                        relative_path: Set(file.to_string()),
                        size_bytes: Set(5),
                        quality_tier: Set(Some("Bluray-1080p".to_string())),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
            .unwrap();
    }

    let preview_spirited = rt
        .importer
        .preview_organize(vt_spirited.summary.id)
        .await
        .unwrap();
    assert_eq!(
        preview_spirited[0].proposed_relative_path,
        "Sen to Chihiro no Kamikakushi (2001).mkv"
    );

    let preview_arrival = rt
        .importer
        .preview_organize(vt_arrival.summary.id)
        .await
        .unwrap();
    assert_eq!(
        preview_arrival[0].proposed_relative_path,
        "Arrival (2016).mkv"
    );
}

#[tokio::test]
async fn importing_single_episodes_over_combined_multi_ep_unlinks_then_retires_file() {
    let (_dir, rt) = test_runtime().await;
    let lib_root = _dir.path().join("tv_multi");
    let dl_dir = _dir.path().join("dl_multi");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.use_ffprobe = false;
    cfg.use_hardlinks = false;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Multi TV".into(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "MultiShow".into(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".into()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![],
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
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-01-01".into()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep One".into()),
                        overview: None,
                        air_date: Some("2025-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep Two".into()),
                        overview: None,
                        air_date: Some("2025-01-08".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let detail = rt.catalog.get_item(show.id).await.unwrap();
    let ep1 = detail.seasons[0].episodes[0].id;
    let ep2 = detail.seasons[0].episodes[1].id;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".into(),
            folder_path: "MultiShow (2025)".into(),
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

    // Import combined S01E01E02 first.
    let combined_src = dl_dir.join("MultiShow.S01E01E02.720p.WEB-DL.mkv");
    std::fs::write(&combined_src, b"combined-720p").unwrap();
    let combined_res = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: combined_src,
            version_target_id: target.summary.id,
            episode_ids: vec![ep1, ep2],
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("MultiShow.S01E01E02.720p.WEB-DL".into()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(combined_res.destination_path.exists());

    // Replace E01 individually: combined file stays alive (still owns E02), E01 is unlinked from it.
    let e1_src = dl_dir.join("MultiShow.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&e1_src, b"ep1-1080p").unwrap();
    let e1_res = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: e1_src,
            version_target_id: target.summary.id,
            episode_ids: vec![ep1],
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("MultiShow.S01E01.1080p.WEB-DL".into()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(e1_res.is_upgrade);
    assert!(combined_res.destination_path.exists());
    let combined_links = marquee_db::entities::media_file_episodes::Entity::find()
        .filter(
            marquee_db::entities::media_file_episodes::Column::MediaFileId
                .eq(combined_res.media_file.id.as_i64()),
        )
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(combined_links.len(), 1);
    assert_eq!(combined_links[0].episode_id, ep2.as_i64());

    // Replace E02 individually: combined file now only owns E02, so it is superseded and deleted.
    let e2_src = dl_dir.join("MultiShow.S01E02.1080p.WEB-DL.mkv");
    std::fs::write(&e2_src, b"ep2-1080p").unwrap();
    let e2_res = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: e2_src,
            version_target_id: target.summary.id,
            episode_ids: vec![ep2],
            mode: ImportMode::Move,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("MultiShow.S01E02.1080p.WEB-DL".into()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(e2_res.is_upgrade);
    assert!(!combined_res.destination_path.exists());
    assert!(
        marquee_db::entities::media_files::Entity::find_by_id(combined_res.media_file.id.as_i64())
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_none()
    );
    assert!(e1_res.destination_path.exists());
    assert!(e2_res.destination_path.exists());
}

#[tokio::test]
async fn pg_concurrent_commit_import_lock_ordering() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };

    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let rt = std::sync::Arc::new(marquee_core::AppRuntime::new(
        db.clone(),
        std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));

    let original_cfg = rt
        .importer
        .get_media_management_config()
        .await
        .expect("load original media management config");
    let mut cfg = original_cfg.clone();
    cfg.use_ffprobe = false;
    cfg.use_hardlinks = false;
    rt.importer
        .update_media_management_config(cfg)
        .await
        .expect("update media management config");

    let dir = tempfile::tempdir().expect("tempdir");
    let movies_root = dir.path().join("movies");
    let downloads_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();

    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: format!("PgImportLock-{suffix}"),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
        .expect("create pg temp library");

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: format!("PgLockMovie-{suffix}"),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(
                ExternalIdProvider::TmdbMovie,
                format!("99{}", u32::from_str_radix(&suffix[..6], 16).unwrap_or(123456)),
            )],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("create pg temp movie");

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: format!("PgLockMovie-{suffix} (2025)"),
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
        .expect("create pg temp target");

    let src_file = downloads_dir.join(format!("PgLockMovie-{suffix}.2025.1080p.WEB-DL.mkv"));
    std::fs::write(&src_file, b"pg-lock-import-payload").unwrap();

    for round in 0..8u32 {
        let rt_imp = rt.clone();
        let rt_mon = rt.clone();
        let vt_id = vt.summary.id;
        let src_path = src_file.clone();
        let toggle = round % 2 == 0;

        let (r_import, r_monitor) = tokio::join!(
            rt_imp.importer.import_file(ImportFileRequest {
                source_path: src_path,
                version_target_id: vt_id,
                episode_ids: vec![],
                mode: ImportMode::Copy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some(format!("PgLockMovie-{suffix}.2025.1080p.WEB-DL")),
                protocol: Some(DownloadProtocol::Torrent),
                indexer_name: None,
                download_client_name: None,
            }),
            rt_mon.targets.set_target_monitored(vt_id, toggle),
        );

        assert!(
            r_import.is_ok(),
            "round {round} import_file failed (possible PG deadlock): {r_import:?}"
        );
        assert!(
            r_monitor.is_ok(),
            "round {round} set_target_monitored failed (possible PG deadlock): {r_monitor:?}"
        );
    }

    // Cleanup temporary PG fixtures and restore global media management config.
    let _ = rt.targets.delete_target(vt.summary.id, false, false).await;
    let mid = movie.id.as_i64();
    let _ = db
        .write_tx(|tx| {
            Box::pin(async move {
                marquee_db::entities::media_items::Entity::delete_by_id(mid)
                    .exec(tx)
                    .await
                    .map(|_| ())
            })
        })
        .await;
    let _ = rt.libraries.delete(lib.id).await;
    rt.importer
        .update_media_management_config(original_cfg)
        .await
        .expect("restore original media management config");
}

#[tokio::test]
async fn organize_and_scan_clear_polluted_codec_release_group_while_preserving_real_groups() {
    use marquee_db::entities::media_files;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let (_dir, rt) = test_runtime().await;
    let movies_root = _dir.path().join("movies_rg_cleanup");
    std::fs::create_dir_all(&movies_root).unwrap();

    let mut cfg = marquee_domain::naming::MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies RG Cleanup".into(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
    let root_id = lib.root_folders[0].id;

    let gmd = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Great Mouse Detective".into(),
            year: Some(1986),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(74),
            content_rating: None,
            original_language: Some("en".into()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "9994".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let real_grp = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Real Group Movie".into(),
            year: Some(2024),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".into()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "9995".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let vt_gmd = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: gmd.id,
            library_id: lib.id,
            root_folder_id: root_id,
            folder_path: "The Great Mouse Detective (1986)".into(),
            label: "Default".into(),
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

    let vt_real = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: real_grp.id,
            library_id: lib.id,
            root_folder_id: root_id,
            folder_path: "Real Group Movie (2024)".into(),
            label: "Default".into(),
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

    let gmd_filename = "The Great Mouse Detective (1986) [480p][MP3 2.0][MPEG4].avi";
    let gmd_dir = movies_root.join("The Great Mouse Detective (1986)");
    std::fs::create_dir_all(&gmd_dir).unwrap();
    std::fs::write(gmd_dir.join(gmd_filename), b"dummy-avi-bytes").unwrap();

    let real_filename = "movie.mkv";
    let real_dir = movies_root.join("Real Group Movie (2024)");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::write(real_dir.join(real_filename), b"dummy-mkv-bytes").unwrap();

    let gmd_media_info = serde_json::json!({
        "resolution": "480p",
        "video_codec": "MPEG4",
        "audio_codec": "MP3",
        "audio_channels": "2.0"
    })
    .to_string();

    let now = chrono::Utc::now().fixed_offset();
    let gmd_tid = vt_gmd.summary.id.as_i64();
    let real_tid = vt_real.summary.id.as_i64();
    let gmd_file_id = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let gmd_row = media_files::ActiveModel {
                    version_target_id: Set(gmd_tid),
                    relative_path: Set(gmd_filename.to_string()),
                    original_filename: Set(Some(gmd_filename.to_string())),
                    size_bytes: Set(15),
                    resolution: Set(Some("480p".to_string())),
                    video_codec: Set(Some("MPEG4".to_string())),
                    audio_codec: Set(Some("MP3".to_string())),
                    audio_channels: Set(Some("2.0".to_string())),
                    release_group: Set(Some("MPEG4".to_string())),
                    media_info_json: Set(Some(gmd_media_info)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                media_files::ActiveModel {
                    version_target_id: Set(real_tid),
                    relative_path: Set(real_filename.to_string()),
                    original_filename: Set(Some(real_filename.to_string())),
                    size_bytes: Set(15),
                    resolution: Set(Some("2160p".to_string())),
                    video_codec: Set(Some("HEVC".to_string())),
                    release_group: Set(Some("HONE-HDR".to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(gmd_row.id)
            })
        })
        .await
        .unwrap();

    // Organize preview must NOT append `-MPEG4`.
    let gmd_preview = rt
        .importer
        .preview_organize(vt_gmd.summary.id)
        .await
        .unwrap();
    assert_eq!(gmd_preview.len(), 1);
    assert_eq!(gmd_preview[0].proposed_relative_path, gmd_filename);
    assert!(!gmd_preview[0].changed);

    // Real stored release group (`HONE-HDR`) must still be preserved for minimal filenames.
    let real_preview = rt
        .importer
        .preview_organize(vt_real.summary.id)
        .await
        .unwrap();
    assert_eq!(real_preview.len(), 1);
    assert!(
        real_preview[0].proposed_relative_path.contains("-HONE-HDR"),
        "expected HONE-HDR in proposed path, got {}",
        real_preview[0].proposed_relative_path
    );

    // Normal target scan (`force_reprobe: false`) must clear polluted DB `release_group = "MPEG4"`.
    let _report = rt
        .scanner
        .scan_target(
            vt_gmd.summary.id,
            ScanOptions {
                force_reprobe: false,
                prune_missing: false,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let refreshed = media_files::Entity::find_by_id(gmd_file_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("media file row should remain");
    assert_eq!(refreshed.release_group, None);
}

#[tokio::test]
async fn wave9b_bulk_organize_validation_empty_scan_and_filtered_ids() {
    use marquee_domain::{LibraryId, MediaFileId, VersionTargetId};
    use std::collections::HashSet;

    let (dir, rt) = test_runtime().await;
    let (movie_prof, _) = create_movie_and_tv_profiles(&rt).await;

    let root1 = dir.path().join("movies1");
    let root2 = dir.path().join("movies2");
    let empty_dir = dir.path().join("empty_dl");
    std::fs::create_dir_all(&root1).unwrap();
    std::fs::create_dir_all(&root2).unwrap();
    std::fs::create_dir_all(&empty_dir).unwrap();

    let lib1 = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 1".to_string(),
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
            root_folders: vec![root1.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let lib2 = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 2".to_string(),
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
            root_folders: vec![root2.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Wave9B Movie".to_string(),
            year: Some(2024),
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
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let vt1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib1.id,
            root_folder_id: lib1.root_folders[0].id,
            folder_path: "Wave9B Movie (2024)".to_string(),
            label: "HD".to_string(),
            edition: None,
            quality_profile_id: Some(movie_prof),
            preferred_language: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let vt2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib2.id,
            root_folder_id: lib2.root_folders[0].id,
            folder_path: "Wave9B Movie (2024)".to_string(),
            label: "4K".to_string(),
            edition: None,
            quality_profile_id: Some(movie_prof),
            preferred_language: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Empty `target_ids`, non-positive, nonexistent, foreign-library, and control-char search must fail.
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(Some(lib1.id), Some(&[]), &[], None)
            .await,
        Err(CoreError::Validation { .. })
    ));
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(
                Some(lib1.id),
                Some(&[VersionTargetId::new(0)]),
                &[],
                None
            )
            .await,
        Err(CoreError::Validation { .. })
    ));
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(
                Some(lib1.id),
                Some(&[VersionTargetId::new(999_999_999)]),
                &[],
                None
            )
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(Some(lib1.id), Some(&[vt2.summary.id]), &[], None)
            .await,
        Err(CoreError::Validation { .. })
    ));
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(Some(LibraryId::new(999_999_999)), None, &[], None)
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.importer
            .validate_bulk_organize_scope(Some(lib1.id), None, &[], Some("bad\0search"))
            .await,
        Err(CoreError::Validation { .. })
    ));
    // Valid scope succeeds.
    rt.importer
        .validate_bulk_organize_scope(Some(lib1.id), Some(&[vt1.summary.id]), &[], None)
        .await
        .unwrap();

    // `apply_organize_filtered` rejects foreign/nonexistent media_file_id.
    let mut bad_fids = HashSet::new();
    bad_fids.insert(MediaFileId::new(999_999_999));
    assert!(matches!(
        rt.importer
            .apply_organize_filtered(vt1.summary.id, Some(&bad_fids))
            .await,
        Err(CoreError::NotFound(_))
    ));

    // `scan_manual_import` on an empty dir validates `version_target_id` first.
    assert!(matches!(
        rt.importer
            .scan_manual_import(&empty_dir, Some(VersionTargetId::new(999_999_999)), false)
            .await,
        Err(CoreError::NotFound(_))
    ));
}
