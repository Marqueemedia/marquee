//! Delay profile hold, supersede, AAD verification, retry backoff, and claim-enforcement tests.

use super::*;

#[tokio::test]
async fn delay_profile_hold_supersede_bypass_and_process_due_grab() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit_srv)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: None,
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

    // Update default delay profile: 60 min torrent delay, bypass only for highest quality
    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // 1. Non-highest quality WEBDL-1080p -> held in pending_delayed_grabs (encrypted URL)
    let out1 = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.WEB-DL.H264-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Idx1".to_string()),
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let hold1 = match out1 {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold for non-highest quality"),
    };
    assert_eq!(hold1.state, DelayedGrabState::Pending);

    // 2. Higher quality Bluray-1080p (also delayed) supersedes hold1!
    let out2 = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:2222222222222222222222222222222222222222".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Idx1".to_string()),
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let hold2 = match out2 {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected Bluray-1080p to supersede hold1 as pending hold"),
    };
    let superseded_list = rt
        .acquisition
        .list_pending_delayed_grabs(
            Some(DelayedGrabState::Superseded),
            None,
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert!(superseded_list.items.iter().any(|h| h.id == hold1.id));

    // Grab hold2 immediately via grab_delayed_now -> transitions Pending -> Grabbed
    let grabbed_from_hold = rt.acquisition.grab_delayed_now(hold2.id).await.unwrap();
    assert_eq!(grabbed_from_hold.state, DownloadState::Queued);

    // Prepare target2 + target3 to verify highest_quality bypass AND cancel_delayed_grab
    let item2 = rt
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
    let prof_id = target.summary.quality_profile_id.unwrap();
    let target2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item2.id,
            library_id: target.summary.library_id,
            root_folder_id: target.summary.root_folder_id,
            label: "Default".to_string(),
            folder_path: "Tenet (2020)".to_string(),
            quality_profile_id: Some(prof_id),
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

    // Verify hold + process_due_delayed_grabs via a ~1s remaining window on target2 before bypass test
    let short_hold = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target2.summary.id,
            episode_ids: vec![],
            release_title: "Tenet.2020.1080p.WEB-DL.H264-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:4444444444444444444444444444444444444444".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now() - ChronoDuration::seconds(7199)), // 120m = 7200s -> 1s left!
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected 1s delay remaining"),
    };
    // Move grab_after_at into the past so process_due_delayed_grabs runs immediately without sleeping.
    {
        use marquee_db::entities::pending_delayed_grabs;
        use sea_orm::{ActiveModelTrait, EntityTrait, Set};
        let hold_id = short_hold.id.as_i64();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let row = pending_delayed_grabs::Entity::find_by_id(hold_id)
                        .one(tx)
                        .await?
                        .expect("pending_delayed_grabs row");
                    let mut active: pending_delayed_grabs::ActiveModel = row.into();
                    active.grab_after_at = Set((Utc::now() - ChronoDuration::seconds(5)).into());
                    active.update(tx).await?;
                    Ok::<_, sea_orm::DbErr>(())
                })
            })
            .await
            .unwrap();
    }
    let due_summary = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert_eq!(due_summary.grabbed, 1);

    // Test bypass_if_highest_quality grabs Remux-2160p immediately on a 3rd target + cancel on a hold!
    let item3 = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Memento".to_string(),
            year: Some(2000),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(113),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "77".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let target3 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item3.id,
            library_id: target.summary.library_id,
            root_folder_id: target.summary.root_folder_id,
            label: "Default".to_string(),
            folder_path: "Memento (2000)".to_string(),
            quality_profile_id: Some(prof_id),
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

    let cancel_hold = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target3.summary.id,
            episode_ids: vec![],
            release_title: "Memento.2000.1080p.WEB-DL-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:5555555555555555555555555555555555555555".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold on target3"),
    };
    let cancelled = rt
        .acquisition
        .cancel_delayed_grab(cancel_hold.id)
        .await
        .unwrap();
    assert_eq!(cancelled.state, DelayedGrabState::Cancelled);

    // Highest-quality fallback Torrent still waits for fallback_protocol_delay_mins (120m)
    // because Usenet is preferred (bypass only waives quality patience, not protocol wait).
    let highest_fallback_out = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target3.summary.id,
            episode_ids: vec![],
            release_title: "Memento.2000.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let fallback_hold = match highest_fallback_out {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => {
            panic!("expected fallback Torrent to still wait for fallback_protocol_delay_mins")
        }
    };
    let _ = rt
        .acquisition
        .cancel_delayed_grab(fallback_hold.id)
        .await
        .unwrap();

    // When preferred_protocol is None (no protocol wait), bypass_if_highest_quality grabs
    // Remux-2160p immediately despite torrent_delay_mins = 60.
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: "Default".to_string(),
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::None,
                usenet_delay_mins: 60,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 0,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    let highest_out = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target3.summary.id,
            episode_ids: vec![],
            release_title: "Memento.2000.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert!(matches!(highest_out, GrabOutcome::Grabbed(_)));
}
#[tokio::test]
async fn delayed_grab_aad_supersede_and_stale_upgrade_conflict() {
    let (dir, rt) = test_runtime().await;
    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    // 3. Delayed grab hardening: per-row AAD, info_hash, supersede on direct grab, conflict on stale upgrade, cancel on permanent error
    let dl_server = MockServer::start().await;
    mount_qbit_auth_and_version(&dl_server, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;

    let seed_relocate_root = dir.path().join("seeding_root");
    let mapped_dl_root = dir.path().join("completed_dl");
    std::fs::create_dir_all(&seed_relocate_root).unwrap();
    std::fs::create_dir_all(&mapped_dl_root).unwrap();

    let live_dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Pipeline".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dl_server.uri(),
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
            seed_relocate_path: Some(seed_relocate_root.to_string_lossy().to_string()),
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 60,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let held = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(live_dc.id),
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: Some(500),
            published_at: Some(Utc::now()),
            info_hash: Some("1111111111111111111111111111111111111111".to_string()),
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let held_id = match held {
        GrabOutcome::Delayed(v) => v.id,
        GrabOutcome::Grabbed(_) => panic!("Expected delayed hold"),
    };
    let held_db = pending_delayed_grabs::Entity::find_by_id(held_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        held_db.info_hash.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );
    // Per-row AAD prevents decrypting a delayed URL under another row's ID
    let wrong_aad = format!("pending_delayed_grabs:download_url_enc:{}", held_id.as_i64() + 999);
    assert!(
        rt.secret_key
            .decrypt_with_aad(&held_db.download_url_enc, wrong_aad.as_bytes())
            .is_err()
    );

    // Put a better 2160p Remux file directly on the target -> grab_delayed_now must detect non-upgrade and mark Superseded
    let better_rel = "Inception (2010) [Remux-2160p].mkv";
    let target_dir = dir.path().join(&target.summary.folder_path);
    std::fs::create_dir_all(&target_dir).unwrap();
    std::fs::write(target_dir.join(better_rel), b"remux").unwrap();
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: target.summary.id,
            relative_path: better_rel.to_string(),
            size_bytes: 5,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: Some("HEVC".to_string()),
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("Bluray".to_string()),
            quality_tier: Some("Remux-2160p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: Some("Inception.2010.2160p.UHD.BluRay.REMUX.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    let stale_grab_err = rt.acquisition.grab_delayed_now(held_id).await;
    assert!(matches!(stale_grab_err, Err(CoreError::Conflict(_))));
    let held_after = pending_delayed_grabs::Entity::find_by_id(held_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held_after.state, DelayedGrabState::Superseded.as_str());

    // Due delayed grab with blocked metadata URL fails validation permanently -> marked Cancelled
    let bad_past = (Utc::now() - ChronoDuration::minutes(5)).fixed_offset();
    let bad_url_hold = rt
        .db
        .write_tx(|tx| {
            let key = Arc::clone(&rt.secret_key);
            Box::pin(async move {
                let inserted = pending_delayed_grabs::ActiveModel {
                    delay_profile_id: Set(Some(default_dp.id.as_i64())),
                    media_item_id: Set(item.id.as_i64()),
                    version_target_id: Set(target.summary.id.as_i64()),
                    indexer_id: Set(None),
                    indexer_name: Set(None),
                    protocol: Set(DownloadProtocol::Usenet.as_str().to_string()),
                    release_title: Set("Inception.2010.2160p.UHD.BluRay.REMUX.DV.BADURL".to_string()),
                    download_url_enc: Set(String::new()),
                    info_hash: Set(None),
                    quality: Set(Some("Remux-2160p".to_string())),
                    custom_format_score: Set(Some(500)),
                    size_bytes: Set(Some(10)),
                    reason: Set("bad url".to_string()),
                    published_at: Set(bad_past),
                    grab_after_at: Set(bad_past),
                    state: Set(DelayedGrabState::Pending.as_str().to_string()),
                    created_at: Set(bad_past),
                    updated_at: Set(bad_past),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let aad = format!("pending_delayed_grabs:download_url_enc:{}", inserted.id);
                let enc = key.encrypt_with_aad("http://169.254.169.254/latest", aad.as_bytes())?;
                let mut active: pending_delayed_grabs::ActiveModel = inserted.into();
                active.download_url_enc = Set(enc);
                active.update(tx).await.map_err(CoreError::from)
            })
        })
        .await
        .unwrap();
    let proc_bad = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert!(proc_bad.failed >= 1);
    let bad_url_after = pending_delayed_grabs::Entity::find_by_id(bad_url_hold.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bad_url_after.state, DelayedGrabState::Cancelled.as_str());

    // Direct grab_release supersedes another overlapping pending delayed hold
    let held2 = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.ALT".to_string(),
            download_url: "magnet:?xt=urn:btih:2222222222222222222222222222222222222222".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(live_dc.id),
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: Some(500),
            published_at: Some(Utc::now()),
            info_hash: Some("2222222222222222222222222222222222222222".to_string()),
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let held2_id = match held2 {
        GrabOutcome::Delayed(v) => v.id,
        GrabOutcome::Grabbed(_) => panic!("Expected held2 delayed"),
    };

    // Direct grab supersedes held2!
    let _td_sample = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.REMUX.DV".to_string(),
            download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(live_dc.id),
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
    let held2_after = pending_delayed_grabs::Entity::find_by_id(held2_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(held2_after.state, DelayedGrabState::Superseded.as_str());

    let _ = dl_server;
}
#[tokio::test]
async fn delayed_grab_validates_inputs_and_avoids_destructive_partial_supersede() {
    let (dir, rt) = test_runtime().await;
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&tv_root).unwrap();

    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV Profile".to_string(),
            media_type: VirtualMediaType::Series,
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
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "WEBDL-1080p".to_string(),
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

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(prof.id),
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

    let series = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Delayed Show".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            external_ids: vec![(ExternalIdProvider::TmdbTv, "900001".to_string())],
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

    let series_detail = rt.catalog.get_item(series.id).await.unwrap();
    let ep1_id = series_detail.seasons[0].episodes[0].id;
    let ep2_id = series_detail.seasons[0].episodes[1].id;

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Delayed Show (2024)".to_string(),
            quality_profile_id: Some(prof.id),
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

    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // Validation: empty release_title and empty episode_ids on series must be rejected before creating a hold.
    let err_empty_title = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![ep1_id],
            release_title: "   ".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await;
    assert!(matches!(err_empty_title, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "release_title"));

    let err_empty_eps = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Delayed.Show.S01E01.1080p.WEB-DL-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await;
    assert!(matches!(err_empty_eps, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "episode_ids"));

    // Hold B (Ep 2, WEBDL-1080p) inserted FIRST, Hold A (Ep 1, Remux-2160p) inserted SECOND.
    let hold_b = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![ep2_id],
            release_title: "Delayed.Show.S01E02.1080p.WEB-DL-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:2222222222222222222222222222222222222222".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold B"),
    };

    let hold_a = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![ep1_id],
            release_title: "Delayed.Show.S01E01.2160p.REMUX-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold A"),
    };

    // Season pack covering [Ep 1, Ep 2] at Bluray-1080p beats Hold B but loses to Hold A.
    // It must return Hold A and leave Hold B untouched as Pending (no destructive partial supersede).
    let pack_out = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![ep1_id, ep2_id],
            release_title: "Delayed.Show.S01.1080p.BluRay-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:4444444444444444444444444444444444444444".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: true,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected existing better hold A"),
    };
    assert_eq!(pack_out.id, hold_a.id);

    let pending = rt
        .acquisition
        .list_pending_delayed_grabs(Some(DelayedGrabState::Pending), None, PageRequest::default())
        .await
        .unwrap();
    let pending_ids: Vec<_> = pending.items.iter().map(|p| p.id).collect();
    assert!(pending_ids.contains(&hold_a.id));
    assert!(
        pending_ids.contains(&hold_b.id),
        "Hold B must remain Pending when candidate season pack is rejected by Hold A"
    );
}
#[tokio::test]
async fn wave2a_delayed_grab_backoff_max_retries_circuit_breaker_and_fallback_propagation() {
    let (dir, rt) = test_runtime().await;
    let (lib, item, prof, target) = setup_movie_target(&rt, dir.path()).await;

    // Create a second movie target so two due Torrent delayed grabs can be processed in one batch.
    let item2 = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Interstellar".to_string(),
            year: Some(2014),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(169),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "157336".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let target2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item2.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Interstellar (2014)".to_string(),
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

    // Download client that rejects adds with HTTP 500 (transient client error).
    let fail_hits = Arc::new(AtomicUsize::new(0));
    let fail_hits_cb = Arc::clone(&fail_hits);
    let dl_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &Request| {
            fail_hits_cb.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(500).set_body_string("client overloaded")
        })
        .mount(&dl_server)
        .await;

    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Failing qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dl_server.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Enable default delay profile (60m torrent delay).
    let default_dp = rt
        .quality
        .list_delay_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.is_default)
        .unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 60,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // 1. Hold two torrent grabs (one with fallback_triggered = true).
    let h1 = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-GRP1".to_string(),
            download_url: "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: true,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(v) => v,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold 1"),
    };
    let h2 = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target2.summary.id,
            episode_ids: vec![],
            release_title: "Interstellar.2014.1080p.BluRay.x264-GRP2".to_string(),
            download_url: "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(v) => v,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold 2"),
    };

    // Verify fallback_triggered persisted on h1.
    let h1_db = pending_delayed_grabs::Entity::find_by_id(h1.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(h1_db.fallback_triggered);

    // Make both due now.
    let past = (Utc::now() - ChronoDuration::minutes(1)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            let ids = vec![h1.id.as_i64(), h2.id.as_i64()];
            Box::pin(async move {
                pending_delayed_grabs::Entity::update_many()
                    .col_expr(
                        pending_delayed_grabs::Column::GrabAfterAt,
                        sea_orm::sea_query::Expr::value(past),
                    )
                    .filter(pending_delayed_grabs::Column::Id.is_in(ids))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    // First tick: h1 fails transiently (retry_count 0 -> 1, backed off +2m), h2 skipped in-batch!
    let s1 = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert_eq!(s1.checked, 2);
    assert_eq!(s1.failed, 1);
    assert_eq!(s1.skipped, 1);
    assert_eq!(
        fail_hits.load(Ordering::SeqCst),
        1,
        "within-batch protocol circuit breaker must skip second torrent grab"
    );
    let h1_after = pending_delayed_grabs::Entity::find_by_id(h1.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h1_after.state, DelayedGrabState::Pending.as_str());
    assert_eq!(h1_after.retry_count, 1);
    assert!(h1_after.grab_after_at.with_timezone(&Utc) > Utc::now());

    let h2_after = pending_delayed_grabs::Entity::find_by_id(h2.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h2_after.state, DelayedGrabState::Pending.as_str());
    assert_eq!(h2_after.retry_count, 0, "skipped row must not burn retry_count");
    assert!(h2_after.grab_after_at.with_timezone(&Utc) > Utc::now());

    // Push h2 to retry_count = 4 and due now -> 5th failure cancels h2 permanently.
    rt.db
        .write_tx(|tx| {
            let h2_id = h2.id.as_i64();
            Box::pin(async move {
                pending_delayed_grabs::Entity::update_many()
                    .col_expr(
                        pending_delayed_grabs::Column::RetryCount,
                        sea_orm::sea_query::Expr::value(4),
                    )
                    .col_expr(
                        pending_delayed_grabs::Column::GrabAfterAt,
                        sea_orm::sea_query::Expr::value(past),
                    )
                    .filter(pending_delayed_grabs::Column::Id.eq(h2_id))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();
    let s2 = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert_eq!(s2.failed, 1);
    let h2_cancelled = pending_delayed_grabs::Entity::find_by_id(h2.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(h2_cancelled.state, DelayedGrabState::Cancelled.as_str());
    assert_eq!(h2_cancelled.retry_count, 5);
    assert!(h2_cancelled.reason.contains("Exceeded max retry attempts"));

    // Now switch to a healthy download client and verify h1 propagates fallback_triggered = true!
    let ok_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&ok_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&ok_server)
        .await;
    rt.acquisition
        .update_download_client(
            dc.id,
            SaveDownloadClientInput {
                options: Default::default(),
                name: "Healthy qBit".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: ok_server.uri(),
                username: Some("admin".to_string()),
                secret: Some("pass".to_string()),
                category_movies: Some("movies".to_string()),
                category_tv: Some("tv".to_string()),
                category_anime: None,
                priority: 1,
                enabled: true,
                remove_completed: false,
                remove_failed: false,
                add_paused: false,
                ignore_tls_errors: false,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let grabbed = rt.acquisition.grab_delayed_now(h1.id).await.unwrap();
    assert!(
        grabbed.fallback_triggered,
        "tracked_download must inherit fallback_triggered=true from pending_delayed_grabs"
    );
    let _ = item;
}
#[tokio::test]
async fn wave2a_delayed_grab_enforces_claims_blocklist_monitoring_and_unaccepted_empty_target() {
    let (dir, rt) = test_runtime().await;
    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    let dl_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Delayed Guards".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dl_server.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let default_dp = rt
        .quality
        .list_delay_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.is_default)
        .unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 60,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // 1. Blocklisted release gets cancelled on grab_delayed_now.
    let h_block = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-BLOCKME".to_string(),
            download_url: "magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(v) => v,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };
    rt.acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(item.id),
            episode_ids: Vec::new(),
            release_title: "Inception.2010.1080p.BluRay.x264-BLOCKME".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_name: None,
            download_id: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
            reason: "corrupt".to_string(),
        })
        .await
        .unwrap();
    assert!(matches!(
        rt.acquisition.grab_delayed_now(h_block.id).await,
        Err(CoreError::Conflict(_))
    ));
    let hb_row = pending_delayed_grabs::Entity::find_by_id(h_block.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hb_row.state, DelayedGrabState::Cancelled.as_str());

    // 2. Unaccepted candidate on an empty target (disallowed tier SD) is rejected by is_delayed_grab_still_upgrade!
    let h_sd = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.480p.DVDRip.x264-SD".to_string(),
            download_url: "magnet:?xt=urn:btih:dddddddddddddddddddddddddddddddddddddddd".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("SD".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(v) => v,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };
    assert!(matches!(
        rt.acquisition.grab_delayed_now(h_sd.id).await,
        Err(CoreError::Conflict(_))
    ));

    // 3. Unmonitored target cancels pending delayed grab.
    let h_unmon = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-UNMON".to_string(),
            download_url: "magnet:?xt=urn:btih:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(v) => v,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };
    rt.db
        .write_tx(|tx| {
            let tid = target.summary.id.as_i64();
            Box::pin(async move {
                version_targets::Entity::update_many()
                    .col_expr(
                        version_targets::Column::Monitored,
                        sea_orm::sea_query::Expr::value(false),
                    )
                    .filter(version_targets::Column::Id.eq(tid))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();
    assert!(matches!(
        rt.acquisition.grab_delayed_now(h_unmon.id).await,
        Err(CoreError::Conflict(_))
    ));
    let hu_row = pending_delayed_grabs::Entity::find_by_id(h_unmon.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hu_row.state, DelayedGrabState::Cancelled.as_str());

    // 4. Active download claim blocks creating a new delayed hold with Conflict.
    let _td = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-ACTIVE".to_string(),
            download_url: "magnet:?xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    let dup_hold = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.UHD.BluRay.REMUX.DV-DUP".to_string(),
            download_url: "magnet:?xt=urn:btih:1111222233334444555566667777888899990000".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: Some("Remux-2160p".to_string()),
            custom_format_score: Some(500),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await;
    assert!(
        matches!(dup_hold, Err(CoreError::Conflict(_))),
        "hold_or_grab_release must reject delayed hold when active download claim already exists"
    );
}

#[tokio::test]
async fn phase0_delay_profile_per_media_type_and_disabled_protocol_rejected() {
    let (_dir, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Phase0".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec!["/tmp/movies-p0".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Phase Zero".to_string(),
            year: Some(2025),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Phase Zero (2025)".to_string(),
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

    // Disabling both protocols must fail validation.
    assert!(matches!(
        rt.quality
            .create_delay_profile(SaveDelayProfileInput {
                name: "Neither".to_string(),
                priority: 1,
                enabled: true,
                is_default: false,
                media_type: marquee_domain::RuleMediaScope::Movie,
                enable_usenet: false,
                enable_torrent: false,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 0,
                fallback_protocol_delay_mins: 0,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            })
            .await,
        Err(CoreError::Validation { .. })
    ));

    // Movie-scoped default disabling torrent wins over global 'any' default.
    let movie_dp = rt
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Movie Usenet Only".to_string(),
            priority: 1,
            enabled: true,
            is_default: true,
            media_type: marquee_domain::RuleMediaScope::Movie,
            enable_usenet: true,
            enable_torrent: false,
            preferred_protocol: PreferredProtocol::Usenet,
            usenet_delay_mins: 0,
            torrent_delay_mins: 0,
            fallback_protocol_delay_mins: 0,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(movie_dp.is_default);
    assert_eq!(movie_dp.media_type, marquee_domain::RuleMediaScope::Movie);

    let err = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Phase.Zero.2025.1080p.WEB-DL-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:2222333344445555666677778888999900001111".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("disables torrent"), "unexpected err: {err}");
}

#[tokio::test]
async fn grab_and_delayed_hold_validate_indexer_and_client_foreign_keys() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    // Configure an active delay profile so bypass_delay=false exercises the delayed validation path.
    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let disabled_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "DisabledQbit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:1".to_string(),
            username: None,
            secret: None,
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: false,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let usenet_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "UsenetSAB".to_string(),
            client_type: DownloadClientType::Sabnzbd,
            base_url: "http://127.0.0.1:1".to_string(),
            username: None,
            secret: Some("key".to_string()),
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 2,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let make_req = |bypass_delay: bool,
                    indexer_id: Option<i64>,
                    download_client_id: Option<i64>| GrabReleaseRequest {
        version_target_id: target.summary.id,
        episode_ids: vec![],
        release_title: "Inception.2010.1080p.WEB-DL.H264-GRP".to_string(),
        download_url: "magnet:?xt=urn:btih:3333333333333333333333333333333333333333".to_string(),
        protocol: DownloadProtocol::Torrent,
        indexer_id: indexer_id.map(marquee_domain::IndexerId::new),
        indexer_name: None,
        download_client_id: download_client_id.map(marquee_domain::DownloadClientId::new),
        quality: Some("WEBDL-1080p".to_string()),
        custom_format_score: Some(0),
        size_bytes: None,
        published_at: Some(Utc::now()),
        info_hash: None,
        is_season_pack: false,
        bypass_delay,
        fallback_triggered: false,
    };

    // 1. Immediate path (bypass_delay = true) + nonexistent indexer_id -> NotFound
    assert!(matches!(
        rt.acquisition
            .hold_or_grab_release(make_req(true, Some(999_999_999), None))
            .await,
        Err(CoreError::NotFound(_))
    ));
    // 2. Delayed path + nonexistent indexer_id -> NotFound
    assert!(matches!(
        rt.acquisition
            .hold_or_grab_release(make_req(false, Some(999_999_999), None))
            .await,
        Err(CoreError::NotFound(_))
    ));
    // 3. Delayed path + nonexistent download_client_id -> NotFound
    assert!(matches!(
        rt.acquisition
            .hold_or_grab_release(make_req(false, None, Some(999_999_999)))
            .await,
        Err(CoreError::NotFound(_))
    ));
    // 4. Delayed path + disabled download_client_id -> Validation (400)
    assert!(matches!(
        rt.acquisition
            .hold_or_grab_release(make_req(false, None, Some(disabled_client.id.as_i64())))
            .await,
        Err(CoreError::Validation { .. })
    ));
    // 5. Delayed path + wrong-protocol download_client_id -> Validation (400)
    assert!(matches!(
        rt.acquisition
            .hold_or_grab_release(make_req(false, None, Some(usenet_client.id.as_i64())))
            .await,
        Err(CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn wave2b_cancel_delayed_grab_blocked_while_submitting_and_cannot_clobber_grabbed() {
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};
    use wiremock::{Request, Respond};

    struct CancelDuringSubmitResponder {
        rt: Arc<AppRuntime>,
        pending_grab_id: marquee_domain::PendingDelayedGrabId,
        cancelled_result: Arc<tokio::sync::Mutex<Option<String>>>,
    }
    impl Respond for CancelDuringSubmitResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let rt = self.rt.clone();
            let pid = self.pending_grab_id;
            let slot = self.cancelled_result.clone();
            let handle = tokio::runtime::Handle::current();
            let _ = std::thread::spawn(move || {
                handle.block_on(async move {
                    let res = rt.acquisition.cancel_delayed_grab(pid).await;
                    let summary = match res {
                        Err(CoreError::Conflict(msg)) => format!("conflict:{msg}"),
                        other => format!("unexpected:{other:?}"),
                    };
                    *slot.lock().await = Some(summary);
                });
            })
            .join();
            ResponseTemplate::new(200).set_body_string("Ok.")
        }
    }

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2b_cancel");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let hold = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "CancelRace.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:1212121212121212121212121212121212121212".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };

    let cancel_result = Arc::new(tokio::sync::Mutex::new(None));
    let qbit = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(CancelDuringSubmitResponder {
            rt: rt.clone(),
            pending_grab_id: hold.id,
            cancelled_result: cancel_result.clone(),
        })
        .mount(&qbit)
        .await;
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitCancelRace".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Mark hold due (no wait) and trigger grab_delayed_now.
    rt.db
        .write_tx(|tx| {
            let hid = hold.id.as_i64();
            let past = (Utc::now() - chrono::Duration::minutes(5)).fixed_offset();
            Box::pin(async move {
                if let Some(row) = marquee_db::entities::pending_delayed_grabs::Entity::find_by_id(hid)
                    .one(tx)
                    .await?
                {
                    let mut active: marquee_db::entities::pending_delayed_grabs::ActiveModel =
                        row.into();
                    active.grab_after_at = Set(past);
                    active.update(tx).await?;
                }
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let td = rt.acquisition.grab_delayed_now(hold.id).await.unwrap();
    assert_eq!(td.state, DownloadState::Queued);
    let recorded_cancel = cancel_result.lock().await.clone().unwrap();
    assert!(
        recorded_cancel.starts_with("conflict:"),
        "expected cancel during submitting to return Conflict, got {recorded_cancel}"
    );
    let reloaded = rt
        .acquisition
        .get_pending_delayed_grab(hold.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.state, DelayedGrabState::Grabbed);

    // Cancelling after Grabbed returns Validation and never clobbers Grabbed.
    let err = rt.acquisition.cancel_delayed_grab(hold.id).await.unwrap_err();
    assert!(matches!(err, CoreError::Validation { .. }), "got {err:?}");
    let after = rt
        .acquisition
        .get_pending_delayed_grab(hold.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.state, DelayedGrabState::Grabbed);
}

#[tokio::test]
async fn wave2b_immediate_grab_after_at_yields_to_existing_superior_hold() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2b_imm");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // Insert a superior pending torrent hold (Bluray-1080p, still delayed).
    let superior = match rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Superior.2025.1080p.BluRay.x264-GRP".into(),
            download_url: "magnet:?xt=urn:btih:2323232323232323232323232323232323232323".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Bluray-1080p".into()),
            custom_format_score: Some(100),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        GrabOutcome::Delayed(d) => d,
        GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };

    // An inferior Usenet release (0 min delay -> grab_after_at <= now) MUST yield to `superior`.
    let out = rt
        .acquisition
        .hold_or_grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inferior.2025.720p.WEB-DL-GRP".into(),
            download_url: "https://example.com/inferior.nzb".into(),
            protocol: DownloadProtocol::Usenet,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-720p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now() - chrono::Duration::hours(2)),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    match out {
        GrabOutcome::Delayed(d) => assert_eq!(d.id, superior.id),
        GrabOutcome::Grabbed(_) => panic!("inferior immediate release must yield to superior hold"),
    }
}

#[tokio::test]
async fn pg_concurrent_grab_and_delayed_lock_ordering() {
    use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter};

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
    let rt = Arc::new(AppRuntime::new(
        db.clone(),
        Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let movies_root = dir.path().join("pg_grab_movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: format!("PgGrabLock-{suffix}"),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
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

    let mut target_ids = Vec::new();
    let mut movie_ids = Vec::new();
    for idx in 0..3u32 {
        let movie = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: format!("PgGrabMovie-{suffix}-{idx}"),
                year: Some(2025),
                overview: None,
                status: Some("released".into()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(100),
                content_rating: None,
                original_language: Some("en".into()),
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(
                    ExternalIdProvider::TmdbMovie,
                    format!("88{}{idx}", u32::from_str_radix(&suffix[..5], 16).unwrap_or(10000)),
                )],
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
                label: "Default".into(),
                folder_path: format!("PgGrabMovie-{suffix}-{idx} (2025)"),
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
        movie_ids.push(movie.id);
        target_ids.push(vt.summary.id);
    }

    let qbit = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    let client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: format!("PgGrabQbit-{suffix}"),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Save & set max_concurrent_downloads to baseline + 1 to verify advisory lock cap
    // enforcement on PG even if prior tests left active rows in a shared database.
    let baseline_active = marquee_db::entities::tracked_downloads::Entity::find()
        .filter(marquee_db::entities::tracked_downloads::Column::State.is_in([
            DownloadState::Submitting.as_str(),
            DownloadState::Queued.as_str(),
            DownloadState::Downloading.as_str(),
        ]))
        .count(rt.db.read().conn())
        .await
        .expect("count baseline active tracked_downloads");
    assert!(
        baseline_active < 100,
        "unexpectedly high baseline active tracked_downloads: {baseline_active}"
    );
    let orig_auto = rt.settings.get_automation().await.unwrap();
    let mut next_auto = orig_auto.clone();
    next_auto.max_concurrent_downloads =
        i32::try_from(baseline_active + 1).expect("baseline_active + 1 fits i32");
    rt.settings.update_automation(next_auto).await.unwrap();

    // Concurrent grabs across 3 distinct targets with cap = 1 MUST allow at most 1 active grab!
    let mut handles = Vec::new();
    for (idx, tid) in target_ids.iter().copied().enumerate() {
        let rt_c = rt.clone();
        let cid = client.id;
        let suffix_s = suffix.to_string();
        handles.push(tokio::spawn(async move {
            rt_c.acquisition
                .grab_release(GrabReleaseRequest {
                    version_target_id: tid,
                    episode_ids: vec![],
                    release_title: format!("PgCap-{suffix_s}-{idx}.2025.1080p.WEB-DL-GRP"),
                    download_url: format!(
                        "magnet:?xt=urn:btih:000000000000000000000000000000000000000{idx}"
                    ),
                    protocol: DownloadProtocol::Torrent,
                    indexer_id: None,
                    indexer_name: None,
                    download_client_id: Some(cid),
                    quality: Some("WEBDL-1080p".into()),
                    custom_format_score: Some(0),
                    size_bytes: None,
                    published_at: Some(Utc::now()),
                    info_hash: None,
                    is_season_pack: false,
                    bypass_delay: false,
                    fallback_triggered: false,
                })
                .await
        }));
    }
    let mut ok_count = 0usize;
    let mut winning_tid = None;
    for h in handles {
        match h.await.unwrap() {
            Ok(td) => {
                ok_count += 1;
                winning_tid = td.version_target_id;
            }
            Err(CoreError::Conflict(_)) => {}
            Err(other) => panic!("unexpected PG concurrent grab error: {other:?}"),
        }
    }
    assert_eq!(ok_count, 1, "PG max_concurrent_downloads=1 must allow exactly 1 concurrent grab");
    let hold_tid = target_ids
        .iter()
        .copied()
        .find(|t| Some(*t) != winning_tid)
        .expect("unused target for phase 2");

    // Concurrent hold_or_grab_release + update_download_client rounds MUST not deadlock (40P01).
    let orig_dp = rt
        .quality
        .list_delay_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.is_default)
        .unwrap();
    let _ = rt
        .quality
        .update_delay_profile(
            orig_dp.id,
            SaveDelayProfileInput {
                name: orig_dp.name.clone(),
                priority: orig_dp.priority,
                enabled: true,
                is_default: true,
                media_type: orig_dp.media_type,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 120,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: Some(1000),
                tag_ids: orig_dp.tag_ids.clone(),
            },
        )
        .await
        .unwrap();

    for round in 0..6u32 {
        let rt_h = rt.clone();
        let rt_u = rt.clone();
        let tid = hold_tid;
        let cid = client.id;
        let name = if round % 2 == 0 {
            format!("PgGrabQbit-{suffix}-A")
        } else {
            format!("PgGrabQbit-{suffix}-B")
        };
        let uri = qbit.uri();
        let (r_hold, r_upd) = tokio::join!(
            rt_h.acquisition.hold_or_grab_release(GrabReleaseRequest {
                version_target_id: tid,
                episode_ids: vec![],
                release_title: format!("PgHold-{suffix}-{round}.2025.1080p.WEB-DL-GRP"),
                download_url: format!(
                    "magnet:?xt=urn:btih:111111111111111111111111111111111111111{round}"
                ),
                protocol: DownloadProtocol::Torrent,
                indexer_id: None,
                indexer_name: None,
                download_client_id: Some(cid),
                quality: Some("WEBDL-1080p".into()),
                custom_format_score: Some(i32::try_from(round).unwrap_or(0)),
                size_bytes: None,
                published_at: Some(Utc::now()),
                info_hash: None,
                is_season_pack: false,
                bypass_delay: false,
                fallback_triggered: false,
            }),
            rt_u.acquisition.update_download_client(
                cid,
                SaveDownloadClientInput {
                    options: Default::default(),
                    name,
                    client_type: DownloadClientType::Qbittorrent,
                    base_url: uri,
                    username: None,
                    secret: Some("tok".into()),
                    category_movies: Some("movies".into()),
                    category_tv: None,
                    category_anime: None,
                    priority: 1,
                    enabled: true,
                    remove_completed: false,
                    remove_failed: false,
                    add_paused: false,
                    ignore_tls_errors: false,
                    seed_relocate_path: None,
                    tag_ids: vec![],
                },
            ),
        );
        assert!(r_hold.is_ok(), "round {round} hold_or_grab_release failed: {r_hold:?}");
        assert!(r_upd.is_ok(), "round {round} update_download_client failed: {r_upd:?}");
    }

    // Cleanup temp PG rows & restore global settings.
    let _ = db
        .write_tx(|tx| {
            let cid = client.id.as_i64();
            let tids: Vec<i64> = target_ids.iter().map(|t| t.as_i64()).collect();
            let mids: Vec<i64> = movie_ids.iter().map(|m| m.as_i64()).collect();
            Box::pin(async move {
                marquee_db::entities::pending_delayed_grabs::Entity::delete_many()
                    .filter(marquee_db::entities::pending_delayed_grabs::Column::VersionTargetId.is_in(tids.clone()))
                    .exec(tx)
                    .await?;
                let td_ids: Vec<i64> = marquee_db::entities::tracked_downloads::Entity::find()
                    .filter(marquee_db::entities::tracked_downloads::Column::ClientId.eq(cid))
                    .all(tx)
                    .await?
                    .into_iter()
                    .map(|r| r.id)
                    .collect();
                if !td_ids.is_empty() {
                    marquee_db::entities::active_download_claims::Entity::delete_many()
                        .filter(
                            marquee_db::entities::active_download_claims::Column::TrackedDownloadId
                                .is_in(td_ids.clone()),
                        )
                        .exec(tx)
                        .await?;
                    marquee_db::entities::tracked_downloads::Entity::delete_many()
                        .filter(marquee_db::entities::tracked_downloads::Column::Id.is_in(td_ids))
                        .exec(tx)
                        .await?;
                }
                marquee_db::entities::version_targets::Entity::delete_many()
                    .filter(marquee_db::entities::version_targets::Column::Id.is_in(tids))
                    .exec(tx)
                    .await?;
                marquee_db::entities::media_items::Entity::delete_many()
                    .filter(marquee_db::entities::media_items::Column::Id.is_in(mids))
                    .exec(tx)
                    .await?;
                marquee_db::entities::download_clients::Entity::delete_by_id(cid)
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await;
    let _ = rt.libraries.delete(lib.id).await;
    let _ = rt
        .quality
        .update_delay_profile(
            orig_dp.id,
            SaveDelayProfileInput {
                name: orig_dp.name,
                priority: orig_dp.priority,
                enabled: orig_dp.enabled,
                is_default: orig_dp.is_default,
                media_type: orig_dp.media_type,
                enable_usenet: orig_dp.enable_usenet,
                enable_torrent: orig_dp.enable_torrent,
                preferred_protocol: orig_dp.preferred_protocol,
                usenet_delay_mins: orig_dp.usenet_delay_mins,
                torrent_delay_mins: orig_dp.torrent_delay_mins,
                fallback_protocol_delay_mins: orig_dp.fallback_protocol_delay_mins,
                min_usenet_age_mins: orig_dp.min_usenet_age_mins,
                bypass_if_highest_quality: orig_dp.bypass_if_highest_quality,
                bypass_if_above_cf_score: orig_dp.bypass_if_above_cf_score,
                tag_ids: orig_dp.tag_ids,
            },
        )
        .await;
    let _ = rt.settings.update_automation(orig_auto).await;
}
