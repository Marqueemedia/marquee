//! Interactive/auto search, scoring, tag routing, protocol filtering, RSS sync, and claim-locking grab tests.

use super::*;

#[tokio::test]
async fn unified_grab_claim_locking_prevents_double_grab_and_releases_on_failure() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;

    let add_calls = Arc::new(AtomicUsize::new(0));
    struct ConditionalAddResponder(Arc<AtomicUsize>);
    impl Respond for ConditionalAddResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // First submit fails (client HTTP 500) so claim lock must be released
                ResponseTemplate::new(500).set_body_string("client unavailable")
            } else {
                ResponseTemplate::new(200).set_body_string("Ok.")
            }
        }
    }

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ConditionalAddResponder(add_calls.clone()))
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

    // 1. First grab fails on client submit -> claim deleted & failure history written
    let failed = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.BluRay.x264-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Manual".to_string()),
            download_client_id: Some(dc.id),
            quality: None,
            custom_format_score: None,
            size_bytes: Some(1_000_000),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await;
    assert!(failed.is_err());

    let claims_after_fail = active_download_claims::Entity::find()
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(claims_after_fail, 0);

    // 2. Second grab succeeds -> state=queued, claim locked, notification outbox queued
    let grabbed = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.2160p.UHD.BluRay.REMUX.DV.HEVC-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Manual".to_string()),
            download_client_id: Some(dc.id),
            quality: None,
            custom_format_score: Some(500),
            size_bytes: Some(2_000_000),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert_eq!(grabbed.state, DownloadState::Queued);
    assert_eq!(
        grabbed.external_id.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );

    // 3. Concurrent double-grab for same target rejected immediately with Conflict before touching client
    let dup = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Inception.2010.1080p.WEB-DL-ALT".to_string(),
            download_url: "magnet:?xt=urn:btih:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(dc.id),
            quality: None,
            custom_format_score: None,
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await;
    assert!(matches!(dup, Err(CoreError::Conflict(_))));
    assert_eq!(add_calls.load(Ordering::SeqCst), 2);

    let history = rt
        .acquisition
        .list_activity_history(
            ActivityHistoryFilter {
                version_target_id: Some(target.summary.id),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(history.items.len(), 2);
    assert!(history.items.iter().any(|h| h.event_type == ActivityEventType::Grabbed));
    assert!(history.items.iter().any(|h| h.event_type == ActivityEventType::Failed));

    let outbox_count = outbox_events::Entity::find()
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(outbox_count, 1);
}
#[tokio::test]
async fn search_scoring_release_profile_filtering_and_rss_sync() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    // Require "REMUX" or ignore "CAMRip" via ReleaseProfile
    rt.quality
        .create_release_profile(SaveReleaseProfileInput {
            name: "No Mini-Encodes".to_string(),
            enabled: true,
            media_type: marquee_domain::RuleMediaScope::Any,
            required: vec![],
            ignored: vec!["CAMRip".to_string(), "/YIFY$/i".to_string()],
            indexer_id: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Zero out default delay profile so RSS sync grabs immediately (global 'any' default must stay enabled)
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
                preferred_protocol: default_dp.preferred_protocol,
                usenet_delay_mins: 0,
                torrent_delay_mins: 0,
                fallback_protocol_delay_mins: 0,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: true,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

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

    let idx_srv = MockServer::start().await;
    let search_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Inception.2010.1080p.BluRay.x264-YIFY</title>
      <guid>g1</guid>
      <enclosure url="magnet:?xt=urn:btih:0000000000000000000000000000000000000001" length="1500000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="100" />
    </item>
    <item>
      <title>Inception.2010.2160p.UHD.BluRay.REMUX.DV.TrueHD.HEVC-FraMeSToR</title>
      <guid>g2</guid>
      <enclosure url="magnet:?xt=urn:btih:0000000000000000000000000000000000000002" length="55000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="15" />
    </item>
  </channel>
</rss>"#;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(search_xml))
        .mount(&idx_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(search_xml))
        .mount(&idx_srv)
        .await;

    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Tracker1".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 2,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. Interactive search ranks accepted DV Remux first and rejects YIFY via release profile
    let search_res = rt
        .acquisition
        .search_target(target.summary.id, None, None, true)
        .await
        .unwrap();
    assert_eq!(search_res.releases.len(), 2);
    assert!(search_res.releases[0].accepted);
    assert_eq!(search_res.releases[0].quality, "Remux-2160p");
    assert_eq!(search_res.releases[0].custom_format_score, 500);
    assert!(!search_res.releases[1].accepted);
    assert!(
        search_res.releases[1]
            .rejection_reasons
            .iter()
            .any(|r| r.contains("No Mini-Encodes"))
    );

    // 2. RSS Sync job picks up g2 automatically and skips on 2nd run via last_rss_guid sentinel
    let job = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: JOB_RSS_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("rss_sync".to_string()),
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
        let j = rt.jobs.get(job.job_id).await.unwrap();
        if !matches!(j.state, JobState::Queued | JobState::Running) {
            assert_eq!(j.state, JobState::Succeeded);
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let summary2 = rt.acquisition.rss_sync(CancellationToken::new()).await.unwrap();
    assert_eq!(summary2.releases_fetched, 0);
}
#[tokio::test]
async fn search_redaction_tv_rejection_season_pack_upgrade_and_rss_watermark() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, dir.path()).await;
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
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit RSS".to_string(),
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
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // 6. Search serialization redaction, TV-as-movie rejection, season-pack per-episode upgrade, RSS watermark & sweep rotation
    let tv_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV 1080p".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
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
                    name: "Bluray-720p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "SD".to_string(),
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

    let _tv_dir = tempfile::tempdir().unwrap();
    let tv_root = _tv_dir.path().join("tv_root");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Library".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof.id),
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
    let tv_item = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Foundation".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "93740".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            tv_item.id,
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
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2021-09-24".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some("2021-10-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                ],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let tv_detail = rt.catalog.get_item(tv_item.id).await.unwrap();
    let ep1_id = tv_detail.seasons[0].episodes[0].id;
    let tv_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: tv_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Foundation (2021)".to_string(),
            quality_profile_id: Some(tv_prof.id),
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
    // Attach Bluray-720p to Ep 1, leave Ep 2 missing
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: tv_target.summary.id,
            relative_path: "Season 01/Foundation S01E01 Bluray-720p.mkv".to_string(),
            size_bytes: 1_500_000_000,
            part_number: None,
            resolution: Some("720p".to_string()),
            video_codec: Some("x264".to_string()),
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("Bluray".to_string()),
            quality_tier: Some("Bluray-720p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: Some("Foundation.S01E01.720p.BluRay.x264.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![ep1_id],
        })
        .await
        .unwrap();

    // Add a second missing movie target so missing_upgrade_sweep(1) demonstrates rotation
    let dune_item = rt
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
    let dune_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: dune_item.id,
            library_id: target.summary.library_id,
            root_folder_id: target.summary.root_folder_id,
            label: "Default".to_string(),
            folder_path: "Dune (2021)".to_string(),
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

    // Delete old indexers so only our search/RSS mock indexer runs
    for old_idx in rt.acquisition.list_indexers().await.unwrap() {
        rt.acquisition.delete_indexer(old_idx.id).await.unwrap();
    }

    let search_idx = MockServer::start().await;
    let search_body = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/database">
  <channel>
    <item>
      <title>Foundation.S01.720p.BluRay.x264-PACK</title>
      <guid>pack-720</guid>
      <enclosure url="SITE/dl?apikey=TOP_SECRET&amp;id=720" length="3000000000" type="application/x-bittorrent" />
      <pubDate>Wed, 01 Dec 2026 10:00:00 +0000</pubDate>
      <torznab:attr name="seeders" value="25" />
    </item>
    <item>
      <title>Foundation.S01.480p.BluRay.x264-DOWNGRADE</title>
      <guid>pack-480</guid>
      <enclosure url="SITE/dl?apikey=TOP_SECRET&amp;id=480" length="500000000" type="application/x-bittorrent" />
      <pubDate>Wed, 02 Dec 2026 12:00:00 +0000</pubDate>
      <torznab:attr name="seeders" value="25" />
    </item>
  </channel>
</rss>"#
        .replace("SITE", &search_idx.uri());
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .respond_with(ResponseTemplate::new(200).set_body_string(search_body))
        .mount(&search_idx)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel></channel></rss>"#,
        ))
        .mount(&search_idx)
        .await;

    // RSS feed checks both out-of-order published_at watermark AND TV-as-movie rejection
    let rss_body = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/database">
  <channel>
    <item>
      <title>Dune.S01E01.2160p.WEB-DL-TVFAKE</title>
      <guid>rss-older-first</guid>
      <enclosure url="SITE/dl?apikey=TOP_SECRET&amp;id=tvfake" length="6000000000" type="application/x-bittorrent" />
      <pubDate>Tue, 01 Dec 2026 08:00:00 +0000</pubDate>
      <torznab:attr name="seeders" value="20" />
    </item>
    <item>
      <title>Foundation.S01E02.1080p.BluRay.x264-NEWEST</title>
      <guid>rss-newest-second</guid>
      <enclosure url="magnet:?xt=urn:btih:6666666666666666666666666666666666666666" length="3500000000" type="application/x-bittorrent" />
      <pubDate>Wed, 02 Dec 2026 18:00:00 +0000</pubDate>
      <torznab:attr name="seeders" value="20" />
    </item>
  </channel>
</rss>"#
        .replace("SITE", &search_idx.uri());
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "search"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss_body))
        .mount(&search_idx)
        .await;

    let idx_3h = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Search/RSS 3H".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: search_idx.uri(),
            api_key: Some(secrecy::SecretString::from("TOP_SECRET".to_string())),
            categories: vec![2000, 5000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // EvaluatedReleaseView JSON omits raw download_url & pack upgrade per-ep check works
    let search_res = rt
        .acquisition
        .search_target(tv_target.summary.id, Some(1), None, false)
        .await
        .unwrap();
    let pack_720 = search_res
        .releases
        .iter()
        .find(|r| r.guid == "pack-720")
        .unwrap();
    let pack_480 = search_res
        .releases
        .iter()
        .find(|r| r.guid == "pack-480")
        .unwrap();
    assert!(
        pack_720.accepted,
        "720p pack covers missing Ep2 without downgrading Ep1"
    );
    assert!(
        !pack_480.accepted,
        "480p pack must be rejected as downgrade of Ep1"
    );
    let serialized = serde_json::to_string(pack_720).unwrap();
    assert!(!serialized.contains("TOP_SECRET"));
    assert!(serialized.contains("download_url_redacted"));

    // RSS rejects Dune.S01E01 for movie target and picks max published_at GUID watermark
    let rss_res = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rss_res.releases_fetched, 2);
    assert_eq!(
        rss_res.grabs_triggered + rss_res.delayed_grabs,
        1,
        "Only Foundation S01E02 should grab; Dune S01E01 must be rejected for movie target (summary={rss_res:?})"
    );
    let idx_db_after = indexers::Entity::find_by_id(idx_3h.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        idx_db_after.last_rss_guid.as_deref(),
        Some("rss-newest-second")
    );

    // missing_upgrade_sweep(1) updates last_searched_at and rotates across all eligible targets without starvation!
    let eligible = version_targets::Entity::find()
        .filter(version_targets::Column::Monitored.eq(true))
        .filter(
            sea_orm::Condition::any()
                .add(version_targets::Column::MissingMonitoredCount.gt(0))
                .add(version_targets::Column::CutoffMet.eq(false)),
        )
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(eligible.len() >= 2);
    for _ in 0..eligible.len() {
        let sweep = rt
            .acquisition
            .missing_upgrade_sweep(1, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(sweep.targets_checked, 1);
    }
    let tv_t_after = version_targets::Entity::find_by_id(tv_target.summary.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let dune_t_after = version_targets::Entity::find_by_id(dune_target.summary.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(tv_t_after.last_searched_at.is_some());
    assert!(dune_t_after.last_searched_at.is_some());
}
#[tokio::test]
async fn indexer_and_download_client_tags_route_search_and_grab() {
    let (dir, rt) = test_runtime().await;
    let mock = MockServer::start().await;

    let anime_tag = rt.tags.create("anime-routing").await.unwrap();
    let other_tag = rt.tags.create("other-routing").await.unwrap();

    // Three blackhole torrent clients: untagged priority 1, anime-tagged priority 5, other-tagged priority 1
    let bh_untagged_dir = dir.path().join("bh-untagged");
    let bh_anime_dir = dir.path().join("bh-anime");
    let bh_other_dir = dir.path().join("bh-other");
    std::fs::create_dir_all(&bh_untagged_dir).unwrap();
    std::fs::create_dir_all(&bh_anime_dir).unwrap();
    std::fs::create_dir_all(&bh_other_dir).unwrap();

    let untagged_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "BH Untagged".into(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_untagged_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: None,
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

    let anime_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "BH Anime".into(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_anime_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 5,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![anime_tag.id],
        })
        .await
        .unwrap();
    assert_eq!(anime_client.tag_ids, vec![anime_tag.id]);

    let _other_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "BH Other".into(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_other_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![other_tag.id],
        })
        .await
        .unwrap();

    // Two indexers: one tagged `anime-routing`, one tagged `other-routing`
    let xml_a = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel>
  <item>
    <title>Inception.2010.1080p.WEB-DL.x264-ANIME</title>
    <guid>guid-anime-1</guid>
    <link>magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa</link>
    <size>2000000000</size>
    <torznab:attr name="seeders" value="25"/>
  </item>
</channel></rss>"#;
    let xml_b = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel>
  <item>
    <title>Inception.2010.1080p.WEB-DL.x264-OTHER</title>
    <guid>guid-other-1</guid>
    <link>magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb</link>
    <size>2000000000</size>
    <torznab:attr name="seeders" value="25"/>
  </item>
</channel></rss>"#;

    Mock::given(method("GET"))
        .and(path("/anime/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml_a))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/other/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(xml_b))
        .mount(&mock)
        .await;

    let anime_idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Anime Indexer".into(),
            protocol: IndexerProtocol::Torznab,
            base_url: format!("{}/anime", mock.uri()),
            api_key: Some(secrecy::SecretString::from("key-a".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".into()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![anime_tag.id],
        })
        .await
        .unwrap();
    assert_eq!(anime_idx.tag_ids, vec![anime_tag.id]);

    let _other_idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Other Indexer".into(),
            protocol: IndexerProtocol::Torznab,
            base_url: format!("{}/other", mock.uri()),
            api_key: Some(secrecy::SecretString::from("key-b".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".into()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![other_tag.id],
        })
        .await
        .unwrap();

    // Verify TagService reports indexer & download_client usage counts
    let tag_summaries = rt.tags.list().await.unwrap();
    let anime_summary = tag_summaries.iter().find(|t| t.id == anime_tag.id).unwrap();
    assert_eq!(anime_summary.indexers, 1);
    assert_eq!(anime_summary.download_clients, 1);
    assert_eq!(anime_summary.total_usages, 2);

    // Setup movie library, quality profile, and two targets: one tagged `anime-routing`, one untagged
    let lib_root = dir.path().join("movies-tag-test");
    std::fs::create_dir_all(&lib_root).unwrap();
    let (lib, item, prof, untagged_target) = setup_movie_target(&rt, &lib_root).await;

    let anime_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Anime Tagged".into(),
            edition: None,
            preferred_language: None,
            folder_path: lib_root
                .join("Inception (2010) [Anime]")
                .to_string_lossy()
                .to_string(),
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![anime_tag.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Search on anime_target must ONLY query `Anime Indexer`, NOT `Other Indexer`
    let anime_search = rt
        .acquisition
        .search_target(anime_target.summary.id, None, None, true)
        .await
        .unwrap();
    assert_eq!(anime_search.indexers_queried, 1);
    assert_eq!(anime_search.releases.len(), 1);
    assert_eq!(anime_search.releases[0].indexer_id, anime_idx.id);

    // Search on untagged_target must query 0 indexers since both indexers are tagged
    let untagged_search = rt
        .acquisition
        .search_target(untagged_target.summary.id, None, None, true)
        .await
        .unwrap();
    assert_eq!(untagged_search.indexers_queried, 0);

    // Grab on anime_target (no explicit client_id) must route to `BH Anime` (priority 5) over `BH Untagged` (priority 1)
    let grab_anime = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: anime_target.summary.id,
            episode_ids: vec![],
            indexer_id: Some(anime_idx.id),
            indexer_name: Some("Anime Indexer".into()),
            download_client_id: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Inception.2010.1080p.WEB-DL.x264-ANIME".into(),
            download_url: "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            info_hash: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into()),
            size_bytes: Some(2_000_000_000),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            published_at: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert_eq!(grab_anime.client_id, anime_client.id);

    // Grab on untagged_target must route to `BH Untagged` (never `BH Other` or `BH Anime`)
    let grab_untagged = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: untagged_target.summary.id,
            episode_ids: vec![],
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Inception.2010.1080p.WEB-DL.x264-UNTAGGED".into(),
            download_url: "magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc".into(),
            info_hash: Some("cccccccccccccccccccccccccccccccccccccccc".into()),
            size_bytes: Some(2_000_000_000),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            published_at: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert_eq!(grab_untagged.client_id, untagged_client.id);
}
#[tokio::test]
async fn interactive_search_allows_targets_without_quality_profile_and_exposes_leechers() {
    let (dir, rt) = test_runtime().await;

    let srv = MockServer::start().await;
    let rss = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Inception.2010.1080p.WEB-DL.DDP5.1.H.264-GRP</title>
      <guid>urn:guid:no-profile-1</guid>
      <link>https://tracker.local/dl/no-profile-1.torrent</link>
      <enclosure url="https://tracker.local/dl/no-profile-1.torrent" length="8500000000" type="application/x-bittorrent" />
      <torznab:attr name="category" value="2000" />
      <torznab:attr name="seeders" value="25" />
      <torznab:attr name="peers" value="31" />
    </item>
  </channel>
</rss>"#;

    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss))
        .mount(&srv)
        .await;

    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Unscored Test Indexer".into(),
            protocol: IndexerProtocol::Torznab,
            base_url: srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".into()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let lib_root = dir.path().join("movies-no-profile");
    std::fs::create_dir_all(&lib_root).unwrap();
    let (lib, item, _prof, _default_target) = setup_movie_target(&rt, &lib_root).await;

    let unscored_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Scanned Unscored".into(),
            edition: None,
            preferred_language: None,
            folder_path: lib_root
                .join("Inception (2010) [Scanned]")
                .to_string_lossy()
                .to_string(),
            quality_profile_id: None,
            monitored: false,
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

    // Interactive search succeeds without a quality profile and returns unscored releases with leechers
    let interactive_res = rt
        .acquisition
        .search_target(unscored_target.summary.id, None, None, true)
        .await
        .expect("interactive search without profile should succeed");
    assert!(!interactive_res.has_quality_profile);
    assert_eq!(interactive_res.releases.len(), 1);
    let rel = &interactive_res.releases[0];
    assert!(rel.accepted);
    assert_eq!(rel.quality, "WEBDL-1080p");
    assert_eq!(rel.quality_rank, None);
    assert_eq!(rel.custom_format_score, 0);
    assert_eq!(rel.seeders, Some(25));
    assert_eq!(rel.leechers, Some(6));
    assert_eq!(rel.peers, Some(31));

    // Automatic search still requires a quality profile
    let auto_err = rt
        .acquisition
        .search_target(unscored_target.summary.id, None, None, false)
        .await
        .expect_err("automatic search without profile should still fail");
    assert!(auto_err.to_string().contains("quality_profile_id"));
}
#[tokio::test]
async fn wave2a_effective_profile_size_limits_and_bad_groups_enabled_toggle() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, prof, _target) = setup_movie_target(&rt, dir.path()).await;

    // 1. get_effective_domain_profile merges global quality_definitions MB/min size limits.
    let eff = rt
        .quality
        .get_effective_domain_profile(prof.id)
        .await
        .unwrap();
    let bluray_tier = eff
        .qualities
        .iter()
        .find(|q| q.name == "Bluray-1080p")
        .unwrap();
    assert!(
        bluray_tier.min_mb_per_min.is_some_and(|v| v > 0.0),
        "global quality_definitions min_mb_per_min must be merged into effective profile"
    );

    // 2. active_bad_groups returns populated list by default, and empty when bad_groups_enabled=false.
    assert!(!rt.quality.active_bad_groups().await.is_empty());

    let auto = marquee_core::AutomationSettings {
        bad_groups_enabled: false,
        ..Default::default()
    };
    rt.config_store
        .set_json(marquee_core::CONFIG_KEY_AUTOMATION, &auto, 1)
        .await
        .unwrap();
    assert!(
        rt.quality.active_bad_groups().await.is_empty(),
        "active_bad_groups must return empty when AutomationSettings.bad_groups_enabled is false"
    );
}
#[tokio::test]
async fn wave2a_auto_search_stops_protocol_fanout_and_skips_partial_episode_overlap() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    // 1. Broken client protocol fan-out cap: 4 accepted torrent releases, failing client -> stops after 2 attempts.
    let fail_adds = Arc::new(AtomicUsize::new(0));
    let fail_adds_cb = Arc::clone(&fail_adds);
    let dl_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dl_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &Request| {
            fail_adds_cb.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(500).set_body_string("down")
        })
        .mount(&dl_server)
        .await;
    let _dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Broken qBit Fanout".to_string(),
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

    let idx_srv = MockServer::start().await;
    let movie_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Inception.2010.1080p.BluRay.x264-GRP1</title>
      <guid>m1</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:1000000000000000000000000000000000000001" length="12000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="40" />
    </item>
    <item>
      <title>Inception.2010.1080p.BluRay.x264-GRP2</title>
      <guid>m2</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:1000000000000000000000000000000000000002" length="12000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="30" />
    </item>
    <item>
      <title>Inception.2010.1080p.BluRay.x264-GRP3</title>
      <guid>m3</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:1000000000000000000000000000000000000003" length="12000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="20" />
    </item>
    <item>
      <title>Inception.2010.1080p.BluRay.x264-GRP4</title>
      <guid>m4</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:1000000000000000000000000000000000000004" length="12000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="10" />
    </item>
  </channel>
</rss>"#;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(movie_xml))
        .mount(&idx_srv)
        .await;
    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Fanout Idx".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000, 5000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let outcome = rt
        .acquisition
        .auto_search_and_grab_detailed(target.summary.id, None, None)
        .await
        .unwrap();
    assert_eq!(outcome.grabbed, 0);
    assert_eq!(
        fail_adds.load(Ordering::SeqCst),
        2,
        "broken-client protocol failure cap must stop fan-out after 2 consecutive failures"
    );
    assert_eq!(outcome.grab_errors.len(), 2);

    // 2. Partial episode overlap guard: S01E01E02 grabbed first -> overlapping S01E02E03 is skipped,
    //    while disjoint S01E03 is grabbed!
    let tv_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV 1080p Overlap".to_string(),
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
    let _tv_dir = tempfile::tempdir().unwrap();
    let tv_root = _tv_dir.path().join("tv_overlap_root");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Overlap".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof.id),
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
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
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
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: (1..=3)
                    .map(|n| UpsertEpisodeInput {
                        episode_number: n,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some(format!("Ep {n}")),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    })
                    .collect(),
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let tv_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: Some(tv_prof.id),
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

    // Replace failing client with a healthy client and indexer returning overlapping multi-ep releases.
    let ok_adds = Arc::new(AtomicUsize::new(0));
    let ok_adds_cb = Arc::clone(&ok_adds);
    let ok_dl = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&ok_dl)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &Request| {
            ok_adds_cb.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&ok_dl)
        .await;
    for old_dc in rt.acquisition.list_download_clients().await.unwrap() {
        rt.acquisition.delete_download_client(old_dc.id).await.unwrap();
    }
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Healthy qBit Overlap".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: ok_dl.uri(),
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

    for old_idx in rt.acquisition.list_indexers().await.unwrap() {
        rt.acquisition.delete_indexer(old_idx.id).await.unwrap();
    }
    let tv_idx_srv = MockServer::start().await;
    let tv_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Severance.S01E01E02.1080p.WEB-DL.x264-GRP</title>
      <guid>ep12</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:2000000000000000000000000000000000000001" length="4000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="50" />
    </item>
    <item>
      <title>Severance.S01E02E03.1080p.WEB-DL.x264-GRP</title>
      <guid>ep23</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:2000000000000000000000000000000000000002" length="4000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="40" />
    </item>
    <item>
      <title>Severance.S01E03.1080p.WEB-DL.x264-GRP</title>
      <guid>ep3</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <enclosure url="magnet:?xt=urn:btih:2000000000000000000000000000000000000003" length="2000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="30" />
    </item>
  </channel>
</rss>"#;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tv_xml))
        .mount(&tv_idx_srv)
        .await;
    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "TV Overlap Idx".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: tv_idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![5000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_out = rt
        .acquisition
        .auto_search_and_grab_detailed(tv_target.summary.id, None, None)
        .await
        .unwrap();
    assert_eq!(
        tv_out.grabbed, 2,
        "should grab S01E01E02 and S01E03 while skipping overlapping S01E02E03"
    );
    assert_eq!(ok_adds.load(Ordering::SeqCst), 2);
    assert!(
        tv_out.grab_errors.is_empty(),
        "overlapping S01E02E03 must be skipped cleanly without conflict errors: {:?}",
        tv_out.grab_errors
    );
}
#[tokio::test]
async fn protocol_aware_indexer_filtering_skips_indexers_without_enabled_download_client() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("movies_proto_filter");
    std::fs::create_dir_all(&lib_root).unwrap();
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, &lib_root).await;

    let tor_hits = Arc::new(AtomicUsize::new(0));
    let nzb_hits = Arc::new(AtomicUsize::new(0));

    let tor_srv = MockServer::start().await;
    {
        let hits = tor_hits.clone();
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(move |_req: &wiremock::Request| {
                hits.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_string(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Inception.2010.1080p.WEB-DL.x264-TOR</title>
      <guid>tor-guid-1</guid>
      <link>magnet:?xt=urn:btih:1111111111111111111111111111111111111111</link>
      <enclosure url="magnet:?xt=urn:btih:1111111111111111111111111111111111111111" length="5000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="20" />
    </item>
  </channel>
</rss>"#,
                )
            })
            .mount(&tor_srv)
            .await;
    }

    let nzb_srv = MockServer::start().await;
    {
        let hits = nzb_hits.clone();
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(move |_req: &wiremock::Request| {
                hits.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_string(
                    r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:newznab="http://www.newznab.com/DTD/2010/feeds/attributes/">
  <channel>
    <item>
      <title>Inception.2010.1080p.WEB-DL.x264-NZB</title>
      <guid>nzb-guid-1</guid>
      <link>https://nzb.local/get/1.nzb</link>
      <enclosure url="https://nzb.local/get/1.nzb" length="5000000000" type="application/x-nzb" />
    </item>
  </channel>
</rss>"#,
                )
            })
            .mount(&nzb_srv)
            .await;
    }

    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Torrent Tracker".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: tor_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Usenet Indexer".to_string(),
            protocol: IndexerProtocol::Newznab,
            base_url: nzb_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 2,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. With ZERO download clients enabled:
    //    - Auto search skips all indexers (0 hits)
    //    - RSS sync skips all indexers (0 hits)
    //    - Interactive search still previews both enabled indexers for onboarding
    let auto_zero = rt
        .acquisition
        .search_target(target.summary.id, None, None, false)
        .await
        .unwrap();
    assert_eq!(auto_zero.indexers_queried, 0);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 0);
    assert_eq!(nzb_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        auto_zero
            .indexer_telemetry
            .iter()
            .filter(|t| t.status == "skipped")
            .count(),
        2
    );

    let rss_zero = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rss_zero.indexers_polled, 0);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 0);
    assert_eq!(nzb_hits.load(Ordering::SeqCst), 0);

    let interactive_zero = rt
        .acquisition
        .search_target(target.summary.id, None, None, true)
        .await
        .unwrap();
    assert_eq!(interactive_zero.indexers_queried, 2);
    assert!(tor_hits.load(Ordering::SeqCst) >= 1);
    assert!(nzb_hits.load(Ordering::SeqCst) >= 1);

    // 2. Enable ONLY a Usenet client (+ keep a disabled Torrent client):
    //    - Auto search, interactive search, and RSS sync MUST only query Usenet (0 new torrent hits!)
    let nzb_dir = dir.path().join("nzb_blackhole");
    let tor_dir = dir.path().join("tor_blackhole");
    std::fs::create_dir_all(&nzb_dir).unwrap();
    std::fs::create_dir_all(&tor_dir).unwrap();

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Usenet BH".to_string(),
            client_type: DownloadClientType::UsenetBlackhole,
            base_url: nzb_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: Some("anime".to_string()),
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

    let tor_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Torrent BH".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: tor_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: Some("anime".to_string()),
            priority: 1,
            enabled: false,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    tor_hits.store(0, Ordering::SeqCst);
    nzb_hits.store(0, Ordering::SeqCst);

    let auto_usenet_only = rt
        .acquisition
        .search_target(target.summary.id, None, None, false)
        .await
        .unwrap();
    assert_eq!(auto_usenet_only.indexers_queried, 1);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 0);
    assert_eq!(nzb_hits.load(Ordering::SeqCst), 1);
    assert!(
        auto_usenet_only
            .indexer_telemetry
            .iter()
            .any(|t| t.indexer_name == "Torrent Tracker" && t.status == "skipped")
    );

    let before_interactive_nzb = nzb_hits.load(Ordering::SeqCst);
    let interactive_usenet_only = rt
        .acquisition
        .search_target(target.summary.id, None, None, true)
        .await
        .unwrap();
    assert_eq!(interactive_usenet_only.indexers_queried, 1);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 0);
    let after_interactive_nzb = nzb_hits.load(Ordering::SeqCst);
    assert!(after_interactive_nzb > before_interactive_nzb);

    let rss_usenet_only = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rss_usenet_only.indexers_polled, 1);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 0);
    assert_eq!(nzb_hits.load(Ordering::SeqCst), after_interactive_nzb + 1);

    // 3. Enable the Torrent client -> both indexers are queried again!
    rt.acquisition
        .update_download_client(
            tor_client.id,
            SaveDownloadClientInput {
                options: Default::default(),
                name: "Torrent BH".to_string(),
                client_type: DownloadClientType::TorrentBlackhole,
                base_url: tor_dir.to_string_lossy().to_string(),
                username: None,
                secret: None,
                category_movies: Some("movies".to_string()),
                category_tv: Some("tv".to_string()),
                category_anime: Some("anime".to_string()),
                priority: 1,
                enabled: true,
                remove_completed: true,
                remove_failed: true,
                add_paused: false,
                ignore_tls_errors: false,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let before_both_nzb = nzb_hits.load(Ordering::SeqCst);
    let both_search = rt
        .acquisition
        .search_target(target.summary.id, None, None, false)
        .await
        .unwrap();
    assert_eq!(both_search.indexers_queried, 2);
    assert_eq!(tor_hits.load(Ordering::SeqCst), 1);
    assert_eq!(nzb_hits.load(Ordering::SeqCst), before_both_nzb + 1);
}
#[tokio::test]
async fn target_preferred_language_and_edition_strict_search_and_fallback() {
    let (tmp, rt) = test_runtime().await;
    let movies_dir = tmp.path().join("movies");
    std::fs::create_dir_all(&movies_dir).unwrap();

    // Simple Mode profile configured as `english_only` — proves a target with
    // `preferred_language = Some("French")` can reuse the same profile without duplication.
    let profile = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "1080p English Only".to_string(),
            media_type: VirtualMediaType::Movie,
            cutoff_quality: "Bluray-1080p".to_string(),
            upgrade_allowed: true,
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: marquee_domain::quality::default_all_tiers(true),
            format_scores: BTreeMap::new(),
            mode: ProfileMode::Simple,
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig {
                enabled: true,
                primary_language: "English".to_string(),
                foreign_audio_policy: "require_primary".to_string(),
                ..Default::default()
            }),
        })
        .await
        .unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(profile.id),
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
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Kingdom of Heaven".to_string(),
            year: Some(2005),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(144),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "1495".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    // Version 1: French audio target (reusing english_only profile!)
    let french_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "French".to_string(),
            folder_path: "Kingdom of Heaven (2005) [French]".to_string(),
            quality_profile_id: Some(profile.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: Some("fr".to_string()), // normalizes to "French"
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    assert_eq!(
        french_target.summary.preferred_language.as_deref(),
        Some("French")
    );

    // Version 2: Director's Cut target
    let dc_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Director's Cut".to_string(),
            folder_path: "Kingdom of Heaven (2005) {edition-Director's Cut}".to_string(),
            quality_profile_id: Some(profile.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("Director's Cut".to_string()),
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

    // Mock Torznab indexer:
    // - ID search (`tmdbid=1495`) returns only plain English theatrical + bare MULTI (no French, no DC)
    // - Targeted text search `Kingdom of Heaven 2005 French` returns a TRUEFRENCH + VOSTFR release
    // - Targeted text search `Kingdom of Heaven 2005 Directors Cut` returns a Directors Cut release
    let idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("tmdbid", "1495"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Kingdom.of.Heaven.2005.1080p.BluRay.x264-GRP</title>
      <guid>en-theatrical</guid>
      <enclosure url="magnet:?xt=urn:btih:3000000000000000000000000000000000000001" length="8000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="50" />
    </item>
    <item>
      <title>Kingdom.of.Heaven.2005.MULTI.1080p.BluRay.x264-GRP</title>
      <guid>bare-multi</guid>
      <enclosure url="magnet:?xt=urn:btih:3000000000000000000000000000000000000002" length="8500000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="40" />
    </item>
  </channel>
</rss>"#,
        ))
        .mount(&idx_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("q", "Kingdom of Heaven 2005 French"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Kingdom.of.Heaven.2005.VOSTFR.1080p.BluRay.x264-GRP</title>
      <guid>vostfr</guid>
      <enclosure url="magnet:?xt=urn:btih:3000000000000000000000000000000000000003" length="8000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="25" />
    </item>
    <item>
      <title>Kingdom.of.Heaven.2005.MULTI.VFF.1080p.BluRay.x264-GRP</title>
      <guid>multi-vff</guid>
      <enclosure url="magnet:?xt=urn:btih:3000000000000000000000000000000000000004" length="9000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="30" />
    </item>
  </channel>
</rss>"#,
        ))
        .mount(&idx_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("q", "Kingdom of Heaven 2005 Directors Cut"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>Kingdom.of.Heaven.2005.Directors.Cut.1080p.BluRay.x264-GRP</title>
      <guid>directors-cut</guid>
      <enclosure url="magnet:?xt=urn:btih:3000000000000000000000000000000000000005" length="11000000000" type="application/x-bittorrent" />
      <torznab:attr name="seeders" value="35" />
    </item>
  </channel>
</rss>"#,
        ))
        .mount(&idx_srv)
        .await;

    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "Targeted Idx".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Need a torrent client so the torrent indexer is eligible.
    let tor_dir = tmp.path().join("tor-bh");
    std::fs::create_dir_all(&tor_dir).unwrap();
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Torrent BH".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: tor_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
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

    // 1. French target: ID search hits are rejected (plain English + bare MULTI),
    // secondary text query fetches French hits, VOSTFR is rejected, MULTI.VFF is accepted!
    let fr_res = rt
        .acquisition
        .search_target(french_target.summary.id, None, None, false)
        .await
        .unwrap();
    let accepted_fr: Vec<&str> = fr_res
        .releases
        .iter()
        .filter(|r| r.accepted)
        .map(|r| r.guid.as_str())
        .collect();
    assert_eq!(accepted_fr, vec!["multi-vff"]);
    let bare_multi = fr_res
        .releases
        .iter()
        .find(|r| r.guid == "bare-multi")
        .unwrap();
    assert!(!bare_multi.accepted);
    assert!(bare_multi
        .rejection_reasons
        .iter()
        .any(|r| r.contains("Target requires language 'French'")));
    let vostfr = fr_res.releases.iter().find(|r| r.guid == "vostfr").unwrap();
    assert!(!vostfr.accepted);

    // 2. Director's Cut target: theatrical hits are rejected, secondary text query finds Directors.Cut!
    let dc_res = rt
        .acquisition
        .search_target(dc_target.summary.id, None, None, false)
        .await
        .unwrap();
    let accepted_dc: Vec<&str> = dc_res
        .releases
        .iter()
        .filter(|r| r.accepted)
        .map(|r| r.guid.as_str())
        .collect();
    assert_eq!(accepted_dc, vec!["directors-cut"]);
    let theatrical = dc_res
        .releases
        .iter()
        .find(|r| r.guid == "en-theatrical")
        .unwrap();
    assert!(!theatrical.accepted);
    assert!(theatrical
        .rejection_reasons
        .iter()
        .any(|r| r.contains("Target requires edition 'Director's Cut'")));
}

#[tokio::test]
async fn sweep_skips_profileless_preair_and_active_claims_without_starving_and_scopes_tv_seasons() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_sweep_audit");
    let tv_root = dir.path().join("tv_sweep_audit");
    let bh_dir = dir.path().join("bh_sweep_audit");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&tv_root).unwrap();
    std::fs::create_dir_all(&bh_dir).unwrap();

    let (lib, _inc_item, prof, active_movie) = setup_movie_target(&rt, &movies_root).await;
    let rf_id = lib.root_folders[0].id;

    // 1. Add a profile-less monitored movie (must be excluded by SQL filter)
    let no_prof_item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Profileless".to_string(),
            year: Some(2020),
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
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: no_prof_item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Profileless (2020)".to_string(),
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

    // 2. Add a pre-air movie (must be skipped without starving the batch)
    let tomorrow = (chrono::Utc::now() + chrono::Duration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    let future_item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "FutureFilm".to_string(),
            year: Some(2027),
            overview: None,
            status: Some("announced".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: Some(tomorrow.clone()),
            digital_release_date: Some(tomorrow.clone()),
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: future_item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "FutureFilm (2027)".to_string(),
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

    // 3. Place an active download claim on active_movie so sweep skips it
    let now = chrono::Utc::now().fixed_offset();
    let claim_tid = active_movie.summary.id.as_i64();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let td = tracked_downloads::ActiveModel {
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("ActiveFilm.2024.1080p.WEB-DL".to_string()),
                    version_target_id: Set(Some(claim_tid)),
                    state: Set(DownloadState::Downloading.as_str().to_string()),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    claim_key: Set(format!("target:{claim_tid}:movie")),
                    tracked_download_id: Set(td.id),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    // 4. Add a valid released movie that MUST be picked and grabbed on missing_upgrade_sweep(1)
    let ready_item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "ReadyFilm".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "998877".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let ready_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: ready_item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "ReadyFilm (2024)".to_string(),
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

    // Enable broadcast_pre_air_guard_enabled and configure lazy <caps> returning tmdbid-only support
    let auto_cfg = marquee_core::settings::AutomationSettings {
        broadcast_pre_air_guard_enabled: true,
        ..Default::default()
    };
    rt.config_store
        .set_json(marquee_core::settings::CONFIG_KEY_AUTOMATION, &auto_cfg, 1)
        .await
        .unwrap();

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<caps><searching>
  <search available="yes" supportedParams="q" />
  <movie-search available="yes" supportedParams="q,tmdbid" />
  <tv-search available="yes" supportedParams="q,tvdbid,season,ep" />
</searching></caps>"#,
        ))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "movie"))
        .and(query_param("tmdbid", "998877"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>ReadyFilm.2024.1080p.WEB-DL.x264-GRP</title>
  <guid>ready-1</guid>
  <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
  <link>magnet:?xt=urn:btih:1212121212121212121212121212121212121212</link>
  <enclosure url="magnet:?xt=urn:btih:1212121212121212121212121212121212121212" length="3000000000" type="application/x-bittorrent" />
  <torznab:attr name="seeders" value="25" />
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&srv)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "BH".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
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
    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "LazyCaps".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![2000, 5000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Even with profile-less, pre-air, and actively-claimed movies ahead in queue, sweep(1) finds ReadyFilm
    // AND lazily probes <caps> once to send tmdbid!
    let sweep = rt
        .acquisition
        .missing_upgrade_sweep(1, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sweep.targets_checked, 1);
    assert_eq!(sweep.grabs_triggered, 1);
    let ready_after = version_targets::Entity::find_by_id(ready_target.summary.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(ready_after.last_searched_at.is_some());

    // 5. Verify season-scoped TV sweep queries `season=1` when Season 1 has 3 missing episodes
    let tv_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV Any".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: false,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: marquee_domain::quality::default_all_tiers(true),
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Sweep".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof.id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Default,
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
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "ScopedShow".to_string(),
            year: Some(2020),
            overview: None,
            status: Some("ended".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TvdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "556677".to_string())],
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
                air_date: Some("2020-01-01".to_string()),
                episodes: (1..=3)
                    .map(|ep| UpsertEpisodeInput {
                        episode_number: ep,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some(format!("Ep {ep}")),
                        overview: None,
                        air_date: Some("2020-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    })
                    .collect(),
            }],
            None,
        )
        .await
        .unwrap();
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "ScopedShow (2020)".to_string(),
            quality_profile_id: Some(tv_prof.id),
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

    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "tvsearch"))
        .and(query_param("tvdbid", "556677"))
        .and(query_param("season", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>ScopedShow.S01.1080p.WEB-DL.x264-GRP</title>
  <guid>scoped-s01</guid>
  <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
  <link>magnet:?xt=urn:btih:3434343434343434343434343434343434343434</link>
  <enclosure url="magnet:?xt=urn:btih:3434343434343434343434343434343434343434" length="4000000000" type="application/x-bittorrent" />
  <torznab:attr name="seeders" value="15" />
</item></channel></rss>"#,
        ))
        .expect(1)
        .mount(&srv)
        .await;

    let tv_sweep = rt
        .acquisition
        .missing_upgrade_sweep(1, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(tv_sweep.targets_checked, 1);
    assert_eq!(tv_sweep.grabs_triggered, 1);
}

#[tokio::test]
async fn rss_sync_ranks_candidates_across_feeds_before_grabbing() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_rss_rank");
    let bh_dir = dir.path().join("bh_rss_rank");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&bh_dir).unwrap();
    let (_lib, _item, _prof, _target) = setup_movie_target(&rt, &movies_root).await;

    let srv_low = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>Inception.2010.1080p.WEB-DL.x264-LOW</title>
  <guid>low-1080</guid>
  <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
  <link>magnet:?xt=urn:btih:5555555555555555555555555555555555555555</link>
  <enclosure url="magnet:?xt=urn:btih:5555555555555555555555555555555555555555" length="4000000000" type="application/x-bittorrent" />
  <torznab:attr name="seeders" value="50" />
</item></channel></rss>"#,
        ))
        .mount(&srv_low)
        .await;

    let srv_high = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<rss><channel><item>
  <title>Inception.2010.2160p.UHD.BluRay.REMUX.HEVC-HIGH</title>
  <guid>high-2160</guid>
  <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
  <link>magnet:?xt=urn:btih:6666666666666666666666666666666666666666</link>
  <enclosure url="magnet:?xt=urn:btih:6666666666666666666666666666666666666666" length="40000000000" type="application/x-bittorrent" />
  <torznab:attr name="seeders" value="5" />
</item></channel></rss>"#,
        ))
        .mount(&srv_high)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "BH".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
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

    for (name, priority, uri) in [("LowFeed", 1, srv_low.uri()), ("HighFeed", 2, srv_high.uri())] {
        rt.acquisition
            .create_indexer(SaveIndexerInput {
                name: name.to_string(),
                protocol: IndexerProtocol::Torznab,
                base_url: uri,
                api_key: Some(secrecy::SecretString::from("k".to_string())),
                categories: vec![2000],
                enabled: true,
                enable_rss: true,
                enable_interactive_search: true,
                enable_automatic_search: true,
                priority,
                rate_limit_per_min: 60,
                minimum_seeders: 0,
                use_proxy: false,
                download_client_id: None,
                api_path: Some("/api".to_string()),
                additional_params: None,
                retention_days: None,
                allow_insecure_tls: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            })
            .await
            .unwrap();
    }

    let sum = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sum.indexers_polled, 2);
    assert_eq!(sum.grabs_triggered, 1, "sum={sum:?}");

    let tracked = tracked_downloads::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(tracked.len(), 1);
    assert_eq!(tracked[0].release_title, "Inception.2010.2160p.UHD.BluRay.REMUX.HEVC-HIGH");
}

#[tokio::test]
async fn grab_failover_prefetches_single_use_torrent_once_and_stops_on_indexer_5xx() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    // Minimal valid bencoded .torrent (single-file dict).
    let torrent_bytes = b"d4:infod6:lengthi100e4:name9:Movie.mkv12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/single-use.torrent"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/x-bittorrent")
                .set_body_bytes(torrent_bytes.as_slice()),
        )
        .expect(1)
        .mount(&idx_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/indexer-500.torrent"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&idx_srv)
        .await;

    let bad_client = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&bad_client)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&bad_client)
        .await;

    let good_client = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&good_client)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&good_client)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "PrimaryFail".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: bad_client.uri(),
            username: Some("admin".into()),
            secret: Some("pass".into()),
            category_movies: Some("movies".into()),
            category_tv: Some("tv".into()),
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
    let good_dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "SecondaryOk".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: good_client.uri(),
            username: Some("admin".into()),
            secret: Some("pass".into()),
            category_movies: Some("movies".into()),
            category_tv: Some("tv".into()),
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

    // 1. Failover succeeds while fetching the single-use tracker URL strictly once.
    let ok_grab = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Movie.2025.1080p.WEB-DL-GRP".into(),
            download_url: format!("{}/dl/single-use.torrent", idx_srv.uri()),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("SingleUse".into()),
            download_client_id: None,
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: None,
            size_bytes: Some(1_000_000_000),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert_eq!(ok_grab.client_id, good_dc.id);

    // Release the active movie claim before testing the indexer 5xx abort path.
    rt.acquisition
        .mark_tracked_download_failed(ok_grab.id, false)
        .await
        .unwrap();

    // 2. Indexer 5xx aborts immediately without re-fetching or hitting either client again.
    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Movie.2025.2160p.WEB-DL-GRP".into(),
            download_url: format!("{}/dl/indexer-500.torrent", idx_srv.uri()),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Flaky".into()),
            download_client_id: None,
            quality: Some("WEBDL-2160p".into()),
            custom_format_score: None,
            size_bytes: Some(2_000_000_000),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::External(_)));
}

#[tokio::test]
async fn whole_series_auto_search_queries_each_monitored_season_separately() {
    use std::sync::Mutex;

    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("tv_multi_season_auto");
    std::fs::create_dir_all(&lib_root).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "MultiSeason Auto TV".into(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "TV MultiSeason Profile".into(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            language: "any".into(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: marquee_domain::quality::default_all_tiers(true),
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "TwoSeasonShow".into(),
            year: Some(2024),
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
            external_ids: vec![(ExternalIdProvider::Tvdb, "919191".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S1 Ep1".into()),
                        overview: None,
                        air_date: Some("2024-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S2 Ep1".into()),
                        overview: None,
                        air_date: Some("2025-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();
    let tv_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "TwoSeasonShow".into(),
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
            inherit_library_default_tags: Some(false),
        })
        .await
        .unwrap();

    let dc_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dc_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dc_srv)
        .await;
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "QBit Multi".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dc_srv.uri(),
            username: Some("admin".into()),
            secret: Some("pass".into()),
            category_movies: Some("movies".into()),
            category_tv: Some("tv".into()),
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

    let seen_seasons = Arc::new(Mutex::new(Vec::<String>::new()));
    let idx_srv = MockServer::start().await;
    {
        let seen = seen_seasons.clone();
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(move |req: &wiremock::Request| {
                let s = req
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "season")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                seen.lock().unwrap().push(s.clone());
                let body = match s.as_str() {
                    "1" => r#"<?xml version="1.0"?><rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item><title>TwoSeasonShow.S01.1080p.WEB-DL-GRP</title><guid>s1-pack</guid><pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate><enclosure url="magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" length="2000000000"/><torznab:attr name="seeders" value="20"/></item></channel></rss>"#,
                    "2" => r#"<?xml version="1.0"?><rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item><title>TwoSeasonShow.S02.1080p.WEB-DL-GRP</title><guid>s2-pack</guid><pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate><enclosure url="magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" length="2000000000"/><torznab:attr name="seeders" value="20"/></item></channel></rss>"#,
                    _ => r#"<?xml version="1.0"?><rss version="2.0"><channel></channel></rss>"#,
                };
                ResponseTemplate::new(200).set_body_string(body)
            })
            .mount(&idx_srv)
            .await;
    }
    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "MultiSeason Idx".into(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![5000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".into()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let out = rt
        .acquisition
        .auto_search_and_grab_detailed(tv_target.summary.id, None, None)
        .await
        .unwrap();
    assert_eq!(out.grabbed, 2);
    let recorded = seen_seasons.lock().unwrap().clone();
    assert!(recorded.contains(&"1".to_string()));
    assert!(recorded.contains(&"2".to_string()));
}

#[tokio::test]
async fn wave2a_finalize_grab_cas_blocks_resurrection_and_preserves_reconciled_state() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use wiremock::Request;
    use wiremock::Respond;

    struct HookResponder {
        db: marquee_db::DbPools,
        target_state: &'static str,
        clear_claims: bool,
        status: u16,
    }
    impl Respond for HookResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let db = self.db.clone();
            let target_state = self.target_state;
            let clear_claims = self.clear_claims;
            let handle = tokio::runtime::Handle::current();
            let _ = std::thread::spawn(move || {
                handle.block_on(async move {
                    db.write_tx(|tx| {
                        Box::pin(async move {
                            let rows = marquee_db::entities::tracked_downloads::Entity::find()
                                .filter(
                                    marquee_db::entities::tracked_downloads::Column::State
                                        .eq(DownloadState::Submitting.as_str()),
                                )
                                .all(tx)
                                .await?;
                            for row in rows {
                                if clear_claims {
                                    marquee_db::entities::active_download_claims::Entity::delete_many()
                                        .filter(
                                            marquee_db::entities::active_download_claims::Column::TrackedDownloadId
                                                .eq(row.id),
                                        )
                                        .exec(tx)
                                        .await?;
                                }
                                let mut active: marquee_db::entities::tracked_downloads::ActiveModel =
                                    row.into();
                                active.state = sea_orm::Set(target_state.to_string());
                                active.update(tx).await?;
                            }
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await
                    .unwrap();
                });
            })
            .join();
            ResponseTemplate::new(self.status).set_body_string(if self.status == 200 {
                "Ok."
            } else {
                "Fails."
            })
        }
    }

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2a_cas");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    // 1. Concurrent Submitting -> Failed during Step B: finalize_grab_success MUST return Conflict
    // and MUST NOT resurrect the failed download back to Queued.
    let qbit1 = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit1, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(HookResponder {
            db: rt.db.clone(),
            target_state: DownloadState::Failed.as_str(),
            clear_claims: true,
            status: 200,
        })
        .mount(&qbit1)
        .await;
    let c1 = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitCAS1".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit1.uri(),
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

    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "CAS.Fail.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(c1.id),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");
    let rows = marquee_db::entities::tracked_downloads::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, DownloadState::Failed.as_str());

    // 2. Concurrent Submitting -> Queued during Step B: finalize_grab_failure MUST NOT overwrite
    // the reconciled Queued state back to Failed or delete its active_download_claims.
    let qbit2 = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit2, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(HookResponder {
            db: rt.db.clone(),
            target_state: DownloadState::Queued.as_str(),
            clear_claims: false,
            status: 500,
        })
        .mount(&qbit2)
        .await;
    let c2 = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitCAS2".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit2.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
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

    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "CAS.Reconciled.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(c2.id),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::External(_)), "got {err:?}");
    let td2 = marquee_db::entities::tracked_downloads::Entity::find()
        .filter(marquee_db::entities::tracked_downloads::Column::ReleaseTitle.eq("CAS.Reconciled.2025.1080p.WEB-DL-GRP"))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td2.state, DownloadState::Queued.as_str());
    let claims = marquee_db::entities::active_download_claims::Entity::find()
        .filter(marquee_db::entities::active_download_claims::Column::TrackedDownloadId.eq(td2.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(!claims.is_empty(), "reconciled claims must be preserved");
}

#[tokio::test]
async fn wave2a_ambiguous_client_error_preserves_submitting_claims_and_skips_failover() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2a_ambig");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    // Client 1: responds normally to auth/version, then truncates body mid-stream on /torrents/add
    // to trigger an ambiguous post-send `reqwest::Error::is_body()`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.contains("/api/v2/torrents/add") {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nOk")
                    .await;
                let _ = sock.shutdown().await;
                drop(sock);
                break;
            } else if req.contains("/api/v2/auth/login") {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nOk.")
                    .await;
            } else {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nv5.0.3")
                    .await;
            }
        }
    });

    // Client 2: healthy secondary failover client — MUST NOT be called!
    let qbit2 = MockServer::start().await;
    let c2_hits = Arc::new(AtomicUsize::new(0));
    let c2_hits_clone = c2_hits.clone();
    mount_qbit_auth_and_version(&qbit2, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(move |_req: &wiremock::Request| {
            c2_hits_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&qbit2)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitAmbigPrimary".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: format!("http://{addr}"),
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
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitAmbigSecondary".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit2.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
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

    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Ambig.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:cccccccccccccccccccccccccccccccccccccccc".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::External(_)), "got {err:?}");
    let _ = server_task.await;
    assert_eq!(c2_hits.load(Ordering::SeqCst), 0, "must NOT fail over on ambiguous transport error");

    let td = marquee_db::entities::tracked_downloads::Entity::find()
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td.state, DownloadState::Submitting.as_str());
    let claims = marquee_db::entities::active_download_claims::Entity::find()
        .filter(marquee_db::entities::active_download_claims::Column::TrackedDownloadId.eq(td.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(!claims.is_empty(), "submitting claims must survive ambiguous error for recovery");
}

#[tokio::test]
async fn wave2a_secondary_failover_skips_disabled_client_and_updates_client_id() {
    use sea_orm::EntityTrait;
    use wiremock::{Request, Respond};

    struct DisableSecondResponder {
        db: marquee_db::DbPools,
        client_id: i64,
    }
    impl Respond for DisableSecondResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let db = self.db.clone();
            let cid = self.client_id;
            let handle = tokio::runtime::Handle::current();
            let _ = std::thread::spawn(move || {
                handle.block_on(async move {
                    db.write_tx(|tx| {
                        Box::pin(async move {
                            if let Some(row) =
                                marquee_db::entities::download_clients::Entity::find_by_id(cid)
                                    .one(tx)
                                    .await?
                            {
                                let mut active: marquee_db::entities::download_clients::ActiveModel =
                                    row.into();
                                active.enabled = sea_orm::Set(false);
                                active.update(tx).await?;
                            }
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await
                    .unwrap();
                });
            })
            .join();
            ResponseTemplate::new(500).set_body_string("primary down")
        }
    }

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2a_failover");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let qbit1 = MockServer::start().await;
    let qbit2 = MockServer::start().await;
    let qbit3 = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit1, "v5.0.3").await;
    mount_qbit_auth_and_version(&qbit2, "v5.0.3").await;
    mount_qbit_auth_and_version(&qbit3, "v5.0.3").await;

    let c2 = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitFailoverDisabledMidFlight".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit2.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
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
    let c3 = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitFailoverHealthy".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit3.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
            category_tv: None,
            category_anime: None,
            priority: 3,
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

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(DisableSecondResponder {
            db: rt.db.clone(),
            client_id: c2.id.as_i64(),
        })
        .mount(&qbit1)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit3)
        .await;

    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitFailoverPrimary".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit1.uri(),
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

    let td = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Failover.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:dddddddddddddddddddddddddddddddddddddddd".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap();
    assert_eq!(td.client_id, c3.id);
    assert_eq!(td.state, DownloadState::Queued);
}

#[tokio::test]
async fn wave2a_blackhole_refuses_unproxied_fallback_when_prefetch_yields_no_bytes() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2a_bh");
    let watch_dir = dir.path().join("watch_w2a_bh");
    std::fs::create_dir_all(&movies_root).unwrap();
    std::fs::create_dir_all(&watch_dir).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let tracker_srv = MockServer::start().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    Mock::given(method("GET"))
        .and(path("/dl/html.torrent"))
        .respond_with(move |_req: &wiremock::Request| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/html")
                .set_body_string("<html>login required</html>")
        })
        .mount(&tracker_srv)
        .await;

    let bh = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "TorrentBH".into(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: watch_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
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

    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "BH.NoBytes.2025.1080p.WEB-DL-GRP".into(),
            download_url: format!("{}/dl/html.torrent", tracker_srv.uri()),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(bh.id),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("refusing unproxied URL fetch"),
        "unexpected error: {err}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "blackhole MUST NOT perform a second unproxied fetch"
    );
}

#[tokio::test]
async fn wave2a_finalize_grab_survives_concurrent_target_deletion_without_fk_500() {
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use wiremock::{Request, Respond};

    struct DeleteTargetResponder {
        db: marquee_db::DbPools,
        target_id: i64,
        status: u16,
    }
    impl Respond for DeleteTargetResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let db = self.db.clone();
            let tid = self.target_id;
            let handle = tokio::runtime::Handle::current();
            let _ = std::thread::spawn(move || {
                handle.block_on(async move {
                    db.write_tx(|tx| {
                        Box::pin(async move {
                            marquee_db::entities::version_targets::Entity::delete_by_id(tid)
                                .exec(tx)
                                .await?;
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await
                    .unwrap();
                });
            })
            .join();
            ResponseTemplate::new(self.status).set_body_string("fail")
        }
    }

    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w2a_del");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (_, _, _, target) = setup_movie_target(&rt, &movies_root).await;

    let qbit = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(DeleteTargetResponder {
            db: rt.db.clone(),
            target_id: target.summary.id.as_i64(),
            status: 500,
        })
        .mount(&qbit)
        .await;
    let c = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBitTargetDeleted".into(),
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

    let err = rt
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "DeletedTarget.2025.1080p.WEB-DL-GRP".into(),
            download_url: "magnet:?xt=urn:btih:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".into(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: Some(c.id),
            quality: Some("WEBDL-1080p".into()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: true,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::External(_)), "got {err:?}");
    let td = marquee_db::entities::tracked_downloads::Entity::find()
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(td.state, DownloadState::Failed.as_str());
    let claims = marquee_db::entities::active_download_claims::Entity::find()
        .filter(marquee_db::entities::active_download_claims::Column::TrackedDownloadId.eq(td.id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(claims.is_empty(), "claims must be cleaned up even after concurrent target delete");
}

#[tokio::test]
async fn wave5c_ongoing_series_rss_and_sweep_include_newly_aired_and_protect_watermarks() {
    let (dir, rt) = test_runtime().await;
    let tv_root = dir.path().join("tv_5c");
    std::fs::create_dir_all(&tv_root).unwrap();

    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "TV 1080p 5C".to_string(),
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
                preferred_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV 5C".to_string(),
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
            monitor_on_scan: true,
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
            title: "OngoingWave5C".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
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
            external_ids: vec![(ExternalIdProvider::Tvdb, "995501".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let past_date = (Utc::now() - ChronoDuration::days(1))
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    rt.catalog
        .sync_seasons_and_episodes(
            item.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(past_date.clone()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        tvdb_id: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some(past_date.clone()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        tvdb_id: None,
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some(past_date.clone()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "OngoingWave5C (2025)".to_string(),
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

    // Simulate stale rollup (missing_monitored_count=0, cutoff_met=true) with
    // available_episode_count (1) < monitored_episode_count (2).
    rt.db
        .write_tx(|tx| {
            let tid = target.summary.id.as_i64();
            Box::pin(async move {
                let row = version_targets::Entity::find_by_id(tid)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: version_targets::ActiveModel = row.into();
                am.missing_monitored_count = Set(0);
                am.cutoff_met = Set(true);
                am.available_episode_count = Set(1);
                am.monitored_episode_count = Set(2);
                am.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    // Failing download client causes transient grab failure -> RSS must NOT advance watermark.
    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&qbit_srv)
        .await;
    let _dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit 5C".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("tok".to_string()),
            category_movies: None,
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

    let rss_srv = MockServer::start().await;
    // Older than the seeded default delay profile's 60-minute fallback delay so grab runs immediately.
    let pub_rfc = (Utc::now() - ChronoDuration::hours(2)).to_rfc2822();
    let rss_body = format!(
        r#"<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel>
          <item>
            <title>OngoingWave5C.S01E02.1080p.WEB-DL-GRP</title>
            <guid>guid-5c-ep2</guid>
            <pubDate>{pub_rfc}</pubDate>
            <enclosure url="magnet:?xt=urn:btih:5555555555555555555555555555555555555555" length="1500000000" type="application/x-bittorrent" />
            <torznab:attr name="category" value="5040" />
            <torznab:attr name="seeders" value="20" />
          </item>
        </channel></rss>"#
    );
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(200).set_body_string(rss_body))
        .mount(&rss_srv)
        .await;
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "RSS 5C".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: rss_srv.uri(),
            api_path: Some("/api".to_string()),
            api_key: None,
            categories: vec![5040],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. RSS picks up the caught-up ongoing show despite stale rollup, attempts grab, fails transiently,
    //    and withholds the RSS watermark.
    let rss_res = rt.acquisition.rss_sync(CancellationToken::new()).await.unwrap();
    assert!(
        !rss_res.errors.is_empty(),
        "expected transient grab error, got {rss_res:?}"
    );
    let idx_after = rt.acquisition.get_indexer(idx.id).await.unwrap();
    assert_eq!(
        idx_after.last_rss_guid, None,
        "RSS watermark must not advance past an uncovered transient grab failure"
    );

    // 2. Missing sweep also picks up the caught-up ongoing show despite stale rollup.
    let sweep_res = rt
        .acquisition
        .missing_upgrade_sweep_scoped(
            5,
            marquee_core::acquisition::SweepScope {
                sweep_mode: marquee_core::acquisition::SweepMode::Missing,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(
        sweep_res.targets_checked >= 1,
        "missing sweep must include caught-up ongoing show with available < monitored"
    );
}

#[tokio::test]
async fn wave5c_auto_sweep_paginates_past_pre_air_nulls_and_skips_failed_cooldown_stamp() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_5c");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (lib, _item, prof, released_target) = setup_movie_target(&rt, &movies_root).await;

    // Seed 6 upcoming pre-air movies with last_searched_at = NULL (exceeding fetch_limit=4 for max_targets=1).
    let future_date = (Utc::now() + ChronoDuration::days(60))
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    for i in 0..6 {
        let m = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: format!("FutureMovie5C_{i}"),
                year: Some(2028),
                overview: None,
                status: Some("announced".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(120),
                content_rating: None,
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: Some(future_date.clone()),
                digital_release_date: Some(future_date.clone()),
                physical_release_date: None,
                genres: vec![],
                external_ids: vec![(ExternalIdProvider::TmdbMovie, format!("{}", 995510 + i))],
                aliases: vec![],
                synced_now: true,
            })
            .await
            .unwrap();
        let _ = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: m.id,
                library_id: lib.id,
                root_folder_id: lib.root_folders[0].id,
                label: "Default".to_string(),
                folder_path: format!("FutureMovie5C_{i} (2028)"),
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
    }

    // Indexer returns HTTP 500 so zero indexers succeed -> last_searched_at must stay NULL.
    let bad_idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .respond_with(ResponseTemplate::new(500).set_body_string("indexer down"))
        .mount(&bad_idx_srv)
        .await;
    let _idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Down 5C".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: bad_idx_srv.uri(),
            api_path: Some("/api".to_string()),
            api_key: None,
            categories: vec![2000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Download client needed so target_search queries the indexer.
    let _dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Dummy qBit 5C".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:19999".to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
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

    // Put released_target in phase 1 (very old last_searched_at) so it sorts behind all 6 NULL pre-air rows.
    let old_ts = (Utc::now() - ChronoDuration::days(10)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            let tid = released_target.summary.id.as_i64();
            Box::pin(async move {
                let row = version_targets::Entity::find_by_id(tid)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: version_targets::ActiveModel = row.into();
                am.last_searched_at = Set(Some(old_ts));
                am.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let sweep = rt
        .acquisition
        .missing_upgrade_sweep(1, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        sweep.targets_checked, 1,
        "sweep must paginate past NULL pre-air movies to reach the released target"
    );
    let after = version_targets::Entity::find_by_id(released_target.summary.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after.last_searched_at,
        Some(old_ts),
        "sweep must not stamp last_searched_at when zero indexers returned ok"
    );
}

#[tokio::test]
async fn audit_force_replace_bypasses_delay_profile_and_searches_all_monitored_seasons() {
    use marquee_core::{EnqueueJobRequest, JOB_TARGET_SEARCH};
    use marquee_db::entities::{
        media_file_episodes, media_files, pending_delayed_grabs, tracked_downloads,
        version_target_episodes,
    };
    use marquee_domain::QueueClass;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use std::sync::Mutex;

    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("tv_force_replace_audit");
    std::fs::create_dir_all(&lib_root).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "ForceReplace Audit TV".into(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "TV ForceReplace Profile".into(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            language: "any".into(),
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".into(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: marquee_domain::quality::default_all_tiers(true),
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "ReplaceAuditShow".into(),
            year: Some(2024),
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
            external_ids: vec![(ExternalIdProvider::Tvdb, "828282".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Broken Ep".into()),
                        overview: None,
                        air_date: Some("2024-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Missing Ep".into()),
                        overview: None,
                        air_date: Some("2025-01-01".into()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();
    let tv_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "ReplaceAuditShow".into(),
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
            inherit_library_default_tags: Some(false),
        })
        .await
        .unwrap();

    // Mark Season 1 Ep 1 as already downloaded & meeting cutoff (zero-gap broken file still on disk)
    // while Season 2 Ep 1 stays missing (!has_file).
    let s1_ep_id = marquee_db::entities::episodes::Entity::find()
        .filter(marquee_db::entities::episodes::Column::MediaItemId.eq(show.id.as_i64()))
        .filter(marquee_db::entities::episodes::Column::SeasonNumber.eq(1))
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap()
        .id;
    let broken_path = lib_root.join("ReplaceAuditShow/Season 01/ReplaceAuditShow - S01E01 - 1080p WEB-DL.mkv");
    std::fs::create_dir_all(broken_path.parent().unwrap()).unwrap();
    std::fs::write(&broken_path, b"broken-video").unwrap();
    let now_ts = Utc::now().fixed_offset();
    rt.db
        .write_tx(|tx| {
            let tid = tv_target.summary.id.as_i64();
            Box::pin(async move {
                let mf = media_files::ActiveModel {
                    version_target_id: Set(tid),
                    relative_path: Set("Season 01/ReplaceAuditShow - S01E01 - 1080p WEB-DL.mkv".into()),
                    size_bytes: Set(1_500_000_000),
                    quality_tier: Set(Some("WEBDL-1080p".into())),
                    custom_format_score: Set(Some(0)),
                    release_group: Set(Some("BROKEN".into())),
                    original_filename: Set(Some("ReplaceAuditShow.S01E01.1080p.WEB-DL-BROKEN.mkv".into())),
                    discovered_at: Set(now_ts),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_file_episodes::ActiveModel {
                    media_file_id: Set(mf.id),
                    episode_id: Set(s1_ep_id),
                }
                .insert(tx)
                .await?;
                let vte = version_target_episodes::Entity::find()
                    .filter(version_target_episodes::Column::VersionTargetId.eq(tid))
                    .filter(version_target_episodes::Column::EpisodeId.eq(s1_ep_id))
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: version_target_episodes::ActiveModel = vte.into();
                am.has_file = Set(true);
                am.cutoff_met = Set(true);
                am.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    // Configure an active 180m Delay Profile with bypass_if_highest_quality = false so normal grabs
    // would be parked in `pending_delayed_grabs`.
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
                usenet_delay_mins: 180,
                torrent_delay_mins: 180,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    let dc_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dc_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&dc_srv)
        .await;
    rt.acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "QBit ForceReplace".into(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dc_srv.uri(),
            username: Some("admin".into()),
            secret: Some("pass".into()),
            category_movies: Some("movies".into()),
            category_tv: Some("tv".into()),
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

    let seen_seasons = Arc::new(Mutex::new(Vec::<String>::new()));
    let idx_srv = MockServer::start().await;
    let recent_pub = Utc::now().to_rfc2822();
    {
        let seen = seen_seasons.clone();
        Mock::given(method("GET"))
            .and(path("/api"))
            .respond_with(move |req: &wiremock::Request| {
                let s = req
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "season")
                    .map(|(_, v)| v.into_owned())
                    .unwrap_or_default();
                seen.lock().unwrap().push(s.clone());
                let body = match s.as_str() {
                    "1" => format!(r#"<?xml version="1.0"?><rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item><title>ReplaceAuditShow.S01.1080p.WEB-DL-GOOD</title><guid>s1-rep</guid><pubDate>{recent_pub}</pubDate><enclosure url="magnet:?xt=urn:btih:1111111111111111111111111111111111111111" length="2000000000"/><torznab:attr name="seeders" value="20"/></item></channel></rss>"#),
                    "2" => format!(r#"<?xml version="1.0"?><rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed"><channel><item><title>ReplaceAuditShow.S02.1080p.WEB-DL-GOOD</title><guid>s2-rep</guid><pubDate>{recent_pub}</pubDate><enclosure url="magnet:?xt=urn:btih:2222222222222222222222222222222222222222" length="2000000000"/><torznab:attr name="seeders" value="20"/></item></channel></rss>"#),
                    _ => r#"<?xml version="1.0"?><rss version="2.0"><channel></channel></rss>"#.to_string(),
                };
                ResponseTemplate::new(200).set_body_string(body)
            })
            .mount(&idx_srv)
            .await;
    }
    rt.acquisition
        .create_indexer(SaveIndexerInput {
            name: "ForceReplace Idx".into(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            categories: vec![5000],
            enabled: true,
            enable_rss: false,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".into()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Run whole-series target_search with force_replace: true (same path as 1-click remediation).
    rt.jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_SEARCH.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: None,
            priority: 0,
            payload: serde_json::json!({
                "version_target_id": tv_target.summary.id.as_i64(),
                "force_replace": true,
            }),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    let dispatched = rt.jobs.dispatch_due_once(&rt).await.unwrap();
    assert_eq!(dispatched, 1);
    rt.tasks.close();
    rt.tasks.wait().await;

    let recorded = seen_seasons.lock().unwrap().clone();
    assert!(
        recorded.contains(&"1".to_string()),
        "whole-series force_replace must include cutoff-met Season 1 alongside missing Season 2, saw {recorded:?}"
    );
    assert!(
        recorded.contains(&"2".to_string()),
        "whole-series force_replace must also search Season 2, saw {recorded:?}"
    );

    let grabs = tracked_downloads::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(
        grabs.len(),
        2,
        "force_replace must grab both seasons immediately instead of parking in delay profile"
    );
    let delayed = pending_delayed_grabs::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(
        delayed.is_empty(),
        "force_replace must not park zero-gap replacements in pending_delayed_grabs"
    );
}
