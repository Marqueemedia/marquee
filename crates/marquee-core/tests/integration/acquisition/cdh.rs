//! Completed Download Handling (CDH) state machine, hygiene, seeding limits, relocation, and manual import tests.

use super::*;

#[tokio::test]
async fn completed_download_handling_state_machine_hygiene_remote_mapping_and_manual_import() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies");
    let local_dl_root = dir.path().join("local_downloads");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&local_dl_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    // Remote path mapping translates `/remote_dl` -> `local_dl_root`
    rt.acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: "/remote_dl".to_string(),
            local_path: local_dl_root.to_string_lossy().to_string(),
        })
        .await
        .unwrap();

    let completed_release_dir = local_dl_root.join("Inception.2010.2160p.REMUX");
    std::fs::create_dir_all(&completed_release_dir).unwrap();
    let completed_mkv =
        completed_release_dir.join("Inception.2010.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP.mkv");
    std::fs::write(&completed_mkv, b"inception-4k-stream").unwrap();

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "name": "Inception.2010.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP.mkv", "size": 19 }
        ])))
        .mount(&qbit_srv)
        .await;

    // Queue state transitions: uploading (seeding) -> second poll: completed/absent -> Imported
    let poll_phase = Arc::new(AtomicUsize::new(0));
    struct QbitQueueResponder(Arc<AtomicUsize>);
    impl Respond for QbitQueueResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let phase = self.0.load(Ordering::SeqCst);
            let items = match phase {
                0 => json!([{
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Inception.2010.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP",
                    "category": "movies",
                    "state": "uploading",
                    "size": 19,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 1.2,
                    "seeding_time": 600,
                    "num_seeds": 5,
                    "content_path": "/remote_dl/Inception.2010.2160p.REMUX",
                    "save_path": "/remote_dl"
                }]),
                1 => json!([]), // removed after seeding -> finalizes ImportedSeeding -> Imported
                2 => json!([{
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Tenet.2020.Packed.Archive",
                    "category": "movies",
                    "state": "pausedUP",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 0.0,
                    "seeding_time": 0,
                    "num_seeds": 2,
                    "content_path": "/remote_dl/Tenet.2020.RAR",
                    "save_path": "/remote_dl"
                }]),
                _ => json!([]),
            };
            ResponseTemplate::new(200).set_body_json(items)
        }
    }

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(QbitQueueResponder(poll_phase.clone()))
        .mount(&qbit_srv)
        .await;

    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Grab movie 1 -> seeding import via CDH + remote path mapping
    let td1 = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: Some(19),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();

    // Check list_queue applies remote path mapping
    let queue_before = rt.acquisition.list_queue().await.unwrap();
    assert_eq!(queue_before.len(), 1);
    assert_eq!(
        queue_before[0].item.mapped_output_path.as_deref(),
        Some(completed_release_dir.to_string_lossy().as_ref())
    );

    // Run CDH cycle 1 (seeding -> ImportedSeeding, claim released!)
    let cdh_job = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: JOB_COMPLETED_DOWNLOAD_HANDLING.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some("cdh:1".to_string()),
            priority: 1,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let j = rt.jobs.get(cdh_job.job_id).await.unwrap();
        if !matches!(j.state, JobState::Queued | JobState::Running) {
            assert_eq!(j.state, JobState::Succeeded);
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let claims_mid = active_download_claims::Entity::find()
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(claims_mid, 0);

    let vt_after = rt.targets.get_target(target.summary.id).await.unwrap();
    assert_eq!(vt_after.summary.file_count, 1);
    assert!(vt_after.summary.cutoff_met);

    // Phase 1: removed from client after seeding -> ImportedSeeding -> Imported
    poll_phase.store(1, Ordering::SeqCst);
    let cdh2 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cdh2.seeding_completed, 1);

    // Phase 2: packed RAR archive -> NeedsManualImport -> recover via manual_import_tracked_download!
    let rar_dir = local_dl_root.join("Tenet.2020.RAR");
    std::fs::create_dir_all(&rar_dir).unwrap();
    std::fs::write(rar_dir.join("tenet.rar"), b"Rar!").unwrap();

    let tenet = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Tenet".to_string(),
            year: Some(2020),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(150),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "577922".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt_tenet = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: tenet.id,
            library_id: target.summary.library_id,
            root_folder_id: target.summary.root_folder_id,
            label: "Default".to_string(),
            folder_path: "Tenet (2020)".to_string(),
            quality_profile_id: target.summary.quality_profile_id,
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

    poll_phase.store(2, Ordering::SeqCst);
    let td2 = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: vt_tenet.summary.id,
            episode_ids: vec![],
            release_title: "Tenet.2020.2160p.REMUX".to_string(),
            download_url: "magnet:?xt=urn:btih:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: None,
            size_bytes: Some(100),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();

    // Default packed_archive_wait_mins (45m) gives external unpackers (e.g. Unpackerr) time
    // before escalating to NeedsManualImport.
    let cdh_wait = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cdh_wait.needs_manual, 0);

    // Setting packed_archive_wait_mins = 0 escalates packed-archive-only downloads immediately.
    let hygiene_nowait = marquee_domain::HygienePolicy {
        packed_archive_wait_mins: 0,
        ..Default::default()
    };
    marquee_core::media_fs::save_hygiene_policy(&rt.config_store, hygiene_nowait)
        .await
        .unwrap();

    let cdh3 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cdh3.needs_manual, 1);

    // Extracted file appears manually -> recover via manual_import_tracked_download!
    let unpacked_mkv = rar_dir.join("Tenet.2020.2160p.UHD.BluRay.REMUX.mkv");
    std::fs::write(&unpacked_mkv, b"unpacked-tenet").unwrap();
    let man_res = rt
        .acquisition
        .manual_import_tracked_download(
            td2.id,
            unpacked_mkv,
            vt_tenet.summary.id,
            vec![],
        )
        .await
        .unwrap();
    assert!(man_res.destination_path.exists());

    // Final check: both td1 and td2 claims released, zero active claims
    let claims_end = active_download_claims::Entity::find()
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(claims_end, 0);
    let _ = td1;
}
#[tokio::test]
async fn cdh_hygiene_seeding_manual_import_confinement_and_stuck_recovery() {
    let (dir, rt) = test_runtime().await;
    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;
    let seed_relocate_root = dir.path().join("seeding_root");
    let mapped_dl_root = dir.path().join("completed_dl");
    std::fs::create_dir_all(&seed_relocate_root).unwrap();
    std::fs::create_dir_all(&mapped_dl_root).unwrap();

    // Mount queue mock for Sample/ hygiene, Torrent non-Move, manual_import confinement, recover_stuck_downloads, backfill
    let seeded_dir = mapped_dl_root.join("Inception.Seed");
    std::fs::create_dir_all(&seeded_dir).unwrap();
    let seeded_mkv = seeded_dir.join("Inception.2010.2160p.UHD.BluRay.REMUX.DV.mkv");
    std::fs::write(&seeded_mkv, b"seeded-torrent-data").unwrap();
    let sample_dir = seeded_dir.join("Sample");
    std::fs::create_dir_all(&sample_dir).unwrap();
    std::fs::write(sample_dir.join("trojan.exe"), b"MZ").unwrap();

    let outside_mkv = dir.path().join("outside_escape.mkv");
    std::fs::write(&outside_mkv, b"escape").unwrap();

    let q_phase = Arc::new(AtomicUsize::new(0));
    let q_phase_c = Arc::clone(&q_phase);
    let seeded_dir_str = seeded_dir.to_string_lossy().to_string();
    let dl_server2 = MockServer::start().await;
    mount_qbit_auth_and_version(&dl_server2, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server2)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&dl_server2)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_req: &Request| {
            let phase = q_phase_c.load(Ordering::SeqCst);
            if phase == 1 {
                ResponseTemplate::new(200).set_body_json(json!([
                    {
                        "hash": "3333333333333333333333333333333333333333",
                        "name": "Inception.2010.2160p.REMUX.DV",
                        "size": 19,
                        "progress": 1.0,
                        "dlspeed": 0,
                        "eta": 0,
                        "state": "uploading",
                        "category": "movies",
                        "content_path": seeded_dir_str,
                        "save_path": seeded_dir_str
                    }
                ]))
            } else if phase == 2 {
                ResponseTemplate::new(200).set_body_json(json!([
                    {
                        "hash": "4444444444444444444444444444444444444444",
                        "name": "Inception.2010.2160p.REMUX.SEEDTEST",
                        "size": 19,
                        "progress": 1.0,
                        "dlspeed": 0,
                        "eta": 0,
                        "state": "uploading",
                        "category": "movies",
                        "content_path": seeded_dir_str,
                        "save_path": seeded_dir_str
                    }
                ]))
            } else if phase == 3 {
                ResponseTemplate::new(200).set_body_json(json!([
                    {
                        "hash": "backfilledhash444",
                        "name": "Stuck Match Title",
                        "size": 19,
                        "progress": 0.5,
                        "dlspeed": 10,
                        "eta": 60,
                        "state": "downloading",
                        "category": "movies",
                        "content_path": seeded_dir_str,
                        "save_path": seeded_dir_str
                    },
                    {
                        "hash": "queuedbackfill555",
                        "name": "Queued Backfill Title",
                        "size": 19,
                        "progress": 0.5,
                        "dlspeed": 10,
                        "eta": 60,
                        "state": "downloading",
                        "category": "movies",
                        "content_path": seeded_dir_str,
                        "save_path": seeded_dir_str
                    }
                ]))
            } else {
                ResponseTemplate::new(200).set_body_json(json!([]))
            }
        })
        .mount(&dl_server2)
        .await;

    let live_dc2 = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
                options: Default::default(),
                name: "qBit Pipeline".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: dl_server2.uri(),
                username: Some("admin".to_string()),
                secret: Some("pass".to_string()),
                category_movies: Some("movies".to_string()),
                category_tv: Some("tv".to_string()),
                category_anime: None,
                priority: 0,
                enabled: true,
                remove_completed: false,
                remove_failed: true,
                add_paused: false,
                ignore_tls_errors: false,
                seed_relocate_path: None,
                tag_ids: vec![],
        })
        .await
        .unwrap();

    let td_sample = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.REMUX.DV".to_string(),
            download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(live_dc2.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: Some(19),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();

    // 4. Sample/trojan.exe triggers hygiene failure on CDH!
    q_phase.store(1, Ordering::SeqCst);
    let cdh_hygiene = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cdh_hygiene.failed, 1);
    let td_sample_after = tracked_downloads::Entity::find_by_id(td_sample.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td_sample_after.state, DownloadState::Failed.as_str());

    // Remove malware, grab SEEDTEST -> Torrent non-Move mode preserves source file!
    std::fs::remove_file(sample_dir.join("trojan.exe")).unwrap();
    q_phase.store(2, Ordering::SeqCst);
    let _td_seed = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.REMUX.SEEDTEST".to_string(),
            download_url: "magnet:?xt=urn:btih:4444444444444444444444444444444444444444".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(live_dc2.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: Some(19),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let cdh_seed = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(cdh_seed.imported, 1);
    assert!(
        seeded_mkv.exists(),
        "Torrent non-Move mode must keep source file for seeding"
    );

    // Test manual_import root confinement & read_only_mode
    rt.acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: live_dc2.id.as_i64().to_string(),
            remote_path: seeded_dir.to_string_lossy().to_string(),
            local_path: mapped_dl_root.to_string_lossy().to_string(),
        })
        .await
        .unwrap();
    let now_old = (Utc::now() - ChronoDuration::minutes(20)).fixed_offset();
    let td_manual = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(Some("manual-test".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Manual Inception".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .map_err(CoreError::from)
            })
        })
        .await
        .unwrap();

    // Escaping client roots must fail validation
    let escape_res = rt
        .acquisition
        .manual_import_tracked_download(
            marquee_domain::TrackedDownloadId::new(td_manual.id),
            outside_mkv,
            target.summary.id,
            vec![],
        )
        .await;
    assert!(matches!(escape_res, Err(CoreError::Validation { .. })));

    // read_only_mode blocks manual import
    let mut cfg = MediaManagementConfig::preset_trash();
    cfg.use_ffprobe = false;
    cfg.read_only_mode = true;
    rt.importer
        .update_media_management_config(cfg.clone())
        .await
        .unwrap();
    let ro_res = rt
        .acquisition
        .manual_import_tracked_download(
            marquee_domain::TrackedDownloadId::new(td_manual.id),
            seeded_mkv.clone(),
            target.summary.id,
            vec![],
        )
        .await;
    assert!(matches!(ro_res, Err(CoreError::Forbidden(_))));
    cfg.read_only_mode = false;
    rt.importer.update_media_management_config(cfg).await.unwrap();

    // 5. recover_stuck_downloads + CDH missing external_id backfill & timeout
    q_phase.store(3, Ordering::SeqCst);
    let stuck_rows = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let s_match = tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(None),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Stuck Match Title".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::Submitting.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s_orphan = tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(None),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Orphan Submit".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::Submitting.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    tracked_download_id: Set(s_orphan.id),
                    claim_key: Set("target:orphan:movie".to_string()),
                    created_at: Set(now_old),
                }
                .insert(tx)
                .await?;
                let s_imp = tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(Some("imp-hang".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Stuck Importing".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::Importing.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let q_backfill = tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(None),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Queued.Backfill.Title".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::Queued.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let q_timeout = tracked_downloads::ActiveModel {
                    client_id: Set(Some(live_dc2.id.as_i64())),
                    external_id: Set(None),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Missing NoExt Timeout".to_string()),
                    media_item_id: Set(Some(item.id.as_i64())),
                    version_target_id: Set(Some(target.summary.id.as_i64())),
                    state: Set(DownloadState::Queued.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now_old),
                    updated_at: Set(now_old),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((s_match.id, s_orphan.id, s_imp.id, q_backfill.id, q_timeout.id))
            })
        })
        .await
        .unwrap();

    let rec_count = rt
        .acquisition
        .recover_stuck_downloads(ChronoDuration::minutes(5), ChronoDuration::minutes(15))
        .await
        .unwrap();
    assert_eq!(rec_count, 3);
    assert_eq!(
        tracked_downloads::Entity::find_by_id(stuck_rows.0)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .external_id
            .as_deref(),
        Some("backfilledhash444")
    );
    assert_eq!(
        tracked_downloads::Entity::find_by_id(stuck_rows.1)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .state,
        DownloadState::Failed.as_str()
    );
    assert_eq!(
        active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(stuck_rows.1))
            .count(rt.db.read().conn())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        tracked_downloads::Entity::find_by_id(stuck_rows.2)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .state,
        DownloadState::NeedsManualImport.as_str()
    );

    // Run CDH for Queued no-external_id backfill & timeout
    let _ = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        tracked_downloads::Entity::find_by_id(stuck_rows.3)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .external_id
            .as_deref(),
        Some("queuedbackfill555")
    );
    assert_eq!(
        tracked_downloads::Entity::find_by_id(stuck_rows.4)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap()
            .state,
        DownloadState::Failed.as_str()
    );

}
#[tokio::test]
async fn torrent_lifecycle_vanish_grace_relocation_unpack_retry_seed_limits_and_stalled_cleanup() {
    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("movies_lib");
    std::fs::create_dir_all(&lib_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &lib_root).await;

    // Configure global AutomationSettings with default seed ratio, stalled cleanup, and cross-seed URL
    let mut auto_cfg = rt.settings.get_automation().await.unwrap();
    auto_cfg.default_seed_ratio_limit = Some(1.5);
    auto_cfg.default_seed_time_limit_mins = Some(60);
    auto_cfg.stalled_cleanup_enabled = true;
    auto_cfg.max_stalled_mins = 10;
    auto_cfg.cross_seed_webhook_url = Some("http://127.0.0.1:2468/api/webhook".to_string());
    rt.settings.update_automation(auto_cfg).await.unwrap();

    // Create a client tag so we can verify tag forwarding on grab
    let client_tag = rt.tags.create("4k-seed").await.unwrap();

    let cache_dir = dir.path().join("cache_dl").join("Matrix.1999");
    let array_root = dir.path().join("array_dl");
    let array_dir = array_root.join("Matrix.1999");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::create_dir_all(&array_dir).unwrap();
    std::fs::write(
        array_dir.join("The.Matrix.1999.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP.mkv"),
        b"matrix-video-bytes",
    )
    .unwrap();
    // Create an active .part unpack marker initially
    let part_marker = array_dir.join("The.Matrix.1999.mkv.part");
    std::fs::write(&part_marker, b"partial").unwrap();

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(wiremock::matchers::body_string_contains("4k-seed"))
        .and(wiremock::matchers::body_string_contains("1.50"))
        .and(wiremock::matchers::body_string_contains("60"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setAutoManagement"))
        .and(wiremock::matchers::body_string_contains("enable=false"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbit_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setLocation"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbit_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&qbit_srv)
        .await;

    let phase = Arc::new(AtomicUsize::new(0));
    let phase_c = Arc::clone(&phase);
    let cache_str = cache_dir.to_string_lossy().to_string();
    let array_str = array_dir.to_string_lossy().to_string();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_req: &Request| {
            let p = phase_c.load(Ordering::SeqCst);
            let body = match p {
                // Phase 0: torrent not yet visible in qBittorrent (vanish grace period must keep it Queued)
                0 => json!([]),
                // Phase 1: completed/seeding on cache_dir -> should trigger setLocation relocation
                1 => json!([{
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "The.Matrix.1999.2160p.REMUX",
                    "category": "movies",
                    "state": "uploading",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 0.2,
                    "seeding_time": 10,
                    "num_seeds": 3,
                    "content_path": cache_str,
                    "save_path": cache_str
                }]),
                // Phase 2: relocated to array_dir, still seeding below ratio limit (0.5 < 1.5)
                2 => json!([{
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "The.Matrix.1999.2160p.REMUX",
                    "category": "movies",
                    "state": "uploading",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 0.5,
                    "seeding_time": 100,
                    "num_seeds": 3,
                    "content_path": array_str,
                    "save_path": array_str
                }]),
                // Phase 3: seeding reached ratio limit (1.8 >= 1.5) while still "uploading" -> CDH removes & finalizes
                3 => json!([{
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "The.Matrix.1999.2160p.REMUX",
                    "category": "movies",
                    "state": "uploading",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 1.8,
                    "seeding_time": 200,
                    "num_seeds": 3,
                    "content_path": array_str,
                    "save_path": array_str
                }]),
                _ => json!([]),
            };
            ResponseTemplate::new(200).set_body_json(body)
        })
        .mount(&qbit_srv)
        .await;

    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Lifecycle".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: Some(array_root.to_string_lossy().to_string()),
            tag_ids: vec![client_tag.id],
        })
        .await
        .unwrap();

    let td = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "The.Matrix.1999.2160p.REMUX".to_string(),
            download_url: "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(100),
            size_bytes: Some(100),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();

    // Phase 0: Missing from queue right after grab -> vanish grace keeps it Queued
    let s0 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s0.removed, 0);
    let r0 = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r0.state, DownloadState::Queued.as_str());

    // Phase 1: Completed on cache_dir -> triggers relocation -> Relocating
    phase.store(1, Ordering::SeqCst);
    let _ = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    let r1 = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r1.state, DownloadState::Relocating.as_str());

    // Phase 2a: Relocated to array_dir, but .part marker present -> waits in unpack window without burning retry_count
    phase.store(2, Ordering::SeqCst);
    let s2a = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s2a.imported, 0);
    assert_eq!(s2a.needs_manual, 0);
    let r2a = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r2a.state, DownloadState::Relocating.as_str());
    assert_eq!(r2a.retry_count, 0);
    assert!(
        r2a.status_message
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("unpack"),
        "expected unpack wait message, got {:?}",
        r2a.status_message
    );

    // Phase 2b: Remove .part marker -> imports cleanly into ImportedSeeding (and enqueues Cross-Seed outbox)
    std::fs::remove_file(&part_marker).unwrap();
    let s2b = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s2b.imported, 1);
    let r2b = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r2b.state, DownloadState::ImportedSeeding.as_str());

    // Phase 3: Seeding ratio 1.8 >= default 1.5 -> removes from client and finalizes Imported
    phase.store(3, Ordering::SeqCst);
    let s3 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s3.seeding_completed, 1);
    let r3 = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r3.state, DownloadState::Imported.as_str());
}
#[tokio::test]
async fn cdh_paused_100pct_torrent_never_bypasses_seed_limits() {
    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("movies_hnr");
    let dl_dir = dir.path().join("dl_hnr");
    std::fs::create_dir_all(&lib_root).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(
        dl_dir.join("Dune.2021.2160p.WEB-DL.x265-GRP.mkv"),
        b"dune-video-bytes",
    )
    .unwrap();

    let (_, _, _, target) = setup_movie_target(&rt, &lib_root).await;

    let mut auto_cfg = rt.settings.get_automation().await.unwrap();
    auto_cfg.default_seed_ratio_limit = Some(1.0);
    auto_cfg.default_seed_time_limit_mins = Some(1440);
    rt.settings.update_automation(auto_cfg).await.unwrap();

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbit_srv)
        .await;

    let delete_calls = Arc::new(AtomicUsize::new(0));
    let delete_calls_c = Arc::clone(&delete_calls);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(move |_req: &Request| {
            delete_calls_c.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&qbit_srv)
        .await;

    let phase = Arc::new(AtomicUsize::new(0));
    let phase_c = Arc::clone(&phase);
    let dl_str = dl_dir.to_string_lossy().to_string();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_req: &Request| {
            let (ratio, seed_time) = match phase_c.load(Ordering::SeqCst) {
                0 => (0.2, 600), // Paused at 100%, under both limits!
                _ => (1.0, 600), // Ratio limit satisfied!
            };
            ResponseTemplate::new(200).set_body_json(json!([{
                "hash": "1111111111111111111111111111111111111111",
                "name": "Dune.2021.2160p.WEB-DL",
                "category": "movies",
                "state": "pausedUP",
                "size": 100,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "eta": 8640000,
                "ratio": ratio,
                "seeding_time": seed_time,
                "num_seeds": 3,
                "content_path": dl_str,
                "save_path": dl_str
            }]))
        })
        .mount(&qbit_srv)
        .await;

    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit HnR Guard".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let td = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Dune.2021.2160p.WEB-DL".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("WEBDL-2160p".to_string()),
            custom_format_score: Some(50),
            size_bytes: Some(100),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();

    // Tick 1: pausedUP at 100%, ratio 0.2 < 1.0, time 10m < 1440m -> imports into ImportedSeeding, ZERO delete calls.
    let s1 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s1.imported, 1);
    assert_eq!(delete_calls.load(Ordering::SeqCst), 0);
    let r1 = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r1.state, DownloadState::ImportedSeeding.as_str());

    // Tick 2: still pausedUP under limits -> stays ImportedSeeding, STILL ZERO delete calls.
    let s2 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s2.seeding_completed, 0);
    assert_eq!(delete_calls.load(Ordering::SeqCst), 0);

    // Tick 3: ratio reaches 1.0 -> removes torrent and transitions to Imported.
    phase.store(1, Ordering::SeqCst);
    let s3 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s3.seeding_completed, 1);
    assert_eq!(delete_calls.load(Ordering::SeqCst), 1);
    let r3 = tracked_downloads::Entity::find_by_id(td.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r3.state, DownloadState::Imported.as_str());
}
#[tokio::test]
async fn cdh_never_deletes_already_in_place_library_file_or_shared_hash_while_sibling_active() {
    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("movies_safe_rm");
    std::fs::create_dir_all(&lib_root).unwrap();
    let (lib, item, prof, target1) = setup_movie_target(&rt, &lib_root).await;

    // Disable movie renaming so destination filename matches source filename exactly (AlreadyInPlace).
    let mut mm = rt.importer.get_media_management_config().await.unwrap();
    mm.rename_movies = false;
    rt.importer.update_media_management_config(mm).await.unwrap();

    let target1_dir = lib_root.join(&target1.summary.folder_path);
    std::fs::create_dir_all(&target1_dir).unwrap();
    let in_place_file = target1_dir.join("Inception.2010.1080p.WEB-DL.mkv");
    std::fs::write(&in_place_file, b"live-library-file-bytes").unwrap();

    // Separate download dir for the shared-hash sibling test.
    let shared_dl_dir = dir.path().join("shared_dl");
    std::fs::create_dir_all(&shared_dl_dir).unwrap();
    std::fs::write(
        shared_dl_dir.join("Inception.2010.2160p.WEB-DL.mkv"),
        b"shared-torrent-bytes",
    )
    .unwrap();

    let target2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "4K Sibling".to_string(),
            edition: None,
            preferred_language: None,
            folder_path: "Inception (2010) [4K]".to_string(),
            quality_profile_id: Some(prof.id),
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

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbit_srv)
        .await;

    let deleted_hashes: Arc<std::sync::Mutex<Vec<String>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let deleted_hashes_c = Arc::clone(&deleted_hashes);
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(move |req: &Request| {
            let body = String::from_utf8_lossy(&req.body).to_string();
            deleted_hashes_c.lock().unwrap().push(body);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&qbit_srv)
        .await;

    let in_place_str = target1_dir.to_string_lossy().to_string();
    let shared_str = shared_dl_dir.to_string_lossy().to_string();
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(move |_req: &Request| {
            ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "2222222222222222222222222222222222222222",
                    "name": "Inception.2010.1080p.WEB-DL",
                    "category": "movies",
                    "state": "pausedUP",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 5.0,
                    "seeding_time": 99999,
                    "num_seeds": 3,
                    "content_path": in_place_str,
                    "save_path": in_place_str
                },
                {
                    "hash": "333333333333333333333333333333333333abcd",
                    "name": "Inception.2010.2160p.WEB-DL",
                    "category": "movies",
                    "state": "pausedUP",
                    "size": 100,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "ratio": 5.0,
                    "seeding_time": 99999,
                    "num_seeds": 3,
                    "content_path": shared_str,
                    "save_path": shared_str
                }
            ]))
        })
        .mount(&qbit_srv)
        .await;

    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Safe Remove".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let (td_inplace_id, td_shared_a_id, td_shared_b_id) = rt
        .db
        .write_tx(|tx| {
            let cid = dc.id.as_i64();
            let mid = item.id.as_i64();
            let t1 = target1.summary.id.as_i64();
            let t2 = target2.summary.id.as_i64();
            Box::pin(async move {
                // Case A: AlreadyInPlace tracked download
                let a = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(t1)),
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("2222222222222222222222222222222222222222".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Inception.2010.1080p.WEB-DL".to_string()),
                    state: Set(DownloadState::Downloading.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(true),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Case B: Two tracked downloads sharing the same infohash with different casing
                // (bypassing case-sensitive DB unique index). Sibling A is ImportedSeeding (ready to
                // clean up), Sibling B is NeedsManualImport (still non-terminal).
                let b1 = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(t2)),
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("333333333333333333333333333333333333abcd".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Inception.2010.2160p.WEB-DL".to_string()),
                    state: Set(DownloadState::ImportedSeeding.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(true),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let b2 = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(t2)),
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("333333333333333333333333333333333333ABCD".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Inception.2010.2160p.WEB-DL (sibling)".to_string()),
                    state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(true),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((a.id, b1.id, b2.id))
            })
        })
        .await
        .unwrap();

    // Tick 1:
    // - AlreadyInPlace transitions directly to Imported WITHOUT calling delete!
    // - Shared hash Sibling A sees non-terminal Sibling B -> transitions to Imported WITHOUT calling delete!
    let _s1 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();

    assert!(
        deleted_hashes.lock().unwrap().is_empty(),
        "neither AlreadyInPlace nor shared-hash with active sibling may invoke delete: {:?}",
        deleted_hashes.lock().unwrap()
    );
    assert!(
        in_place_file.exists(),
        "live library file imported AlreadyInPlace must remain intact"
    );

    let r_inplace = tracked_downloads::Entity::find_by_id(td_inplace_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        r_inplace.state,
        DownloadState::Imported.as_str(),
        "AlreadyInPlace must skip ImportedSeeding and transition directly to Imported (msg={:?})",
        r_inplace.status_message
    );
    assert!(
        r_inplace
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("already in place"),
        "expected already-in-place status message, got {:?}",
        r_inplace.status_message
    );
    let r_shared_a = tracked_downloads::Entity::find_by_id(td_shared_a_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r_shared_a.state, DownloadState::Imported.as_str());

    // Now move Sibling B to ImportedSeeding (while Sibling A is now terminal Imported).
    // Tick 2 MUST delete hash 3333... (and STILL never 2222...).
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = tracked_downloads::Entity::find_by_id(td_shared_b_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut act: tracked_downloads::ActiveModel = row.into();
                act.state = Set(DownloadState::ImportedSeeding.as_str().to_string());
                act.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let _s2 = rt
        .acquisition
        .process_completed_downloads(CancellationToken::new())
        .await
        .unwrap();

    let deletes = deleted_hashes.lock().unwrap().clone();
    assert_eq!(deletes.len(), 1);
    assert!(
        deletes[0]
            .to_ascii_lowercase()
            .contains("333333333333333333333333333333333333abcd")
    );
    assert!(!deletes[0].contains("2222222222222222222222222222222222222222"));
}
