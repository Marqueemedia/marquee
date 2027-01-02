//! Unit and integration tests for Completed Download Handling (CDH) poll cycles.
//!
//! Owns tests covering stall/slow hygiene classification, vanish-grace matching, import execution,
//! outbox emissions, and state transitions across `acquisition::cdh`. Does *not* contain production code.
//! Invariant: compiled only under `#[cfg(test)]` using isolated `AppRuntime` and `wiremock` servers.

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use chrono::{Duration, Utc};
    use marquee_db::entities::{
        active_download_claims, delay_profiles, download_clients, episodes, indexers, libraries,
        media_items, outbox_events, pending_delayed_grabs, root_folders, seasons,
        tracked_download_episodes, tracked_downloads, version_targets,
    };
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{
        DownloadClientType, DownloadProtocol, DownloadState, EpisodeId, TrackedDownloadId,
        VersionTargetId,
    };
    use marquee_integrations::downloads::QueueItem;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use serde_json::json;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::CdhCycleSummary;
    use super::super::hygiene::{
        SlowOrStalledReason, classify_slow_or_stalled, has_recovered_from_stall,
        is_download_stalled,
    };
    use super::super::import_exec::is_corrupt_media_import_error;
    use super::super::polling::{
        BLACKHOLE_VANISH_GRACE_SECS, DEFAULT_VANISH_GRACE_SECS, find_live_item,
        find_matching_external_id_candidates, vanish_grace_seconds,
    };
    use crate::media_fs::{
        OUTBOX_TOPIC_CROSS_SEED_WEBHOOK, OUTBOX_TOPIC_MEDIA_SERVER_REFRESH,
        OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
    };
    use crate::{AppRuntime, SecretKey};

    fn make_queue_item(
        client_id: &str,
        client_type: DownloadClientType,
        external_id: &str,
        title: &str,
        status: &str,
    ) -> QueueItem {
        QueueItem {
            client_id: client_id.to_string(),
            client_name: format!("Client {client_id}"),
            client_type,
            protocol: DownloadProtocol::Torrent,
            external_id: external_id.to_string(),
            title: title.to_string(),
            category: Some("movies".to_string()),
            labels: Vec::new(),
            status: status.to_string(),
            status_detail: None,
            size_bytes: 1_000_000,
            remaining_bytes: 1_000_000,
            progress_pct: 0.0,
            download_speed_bps: 0,
            eta_seconds: None,
            seed_ratio: None,
            seed_time_secs: None,
            is_metadata_stalled: false,
            is_stalled: false,
            seeder_count: Some(0),
            remote_output_path: None,
            mapped_output_path: None,
            output_path_is_shared_root: false,
            fatal_tracker_error: None,
            is_actively_uploading: false,
            error_message: None,
        }
    }

    #[test]
    fn stalled_detection_never_marks_queued_downloads_stalled() {
        let mut queued = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash1",
            "Queued.Movie.2025",
            "queued",
        );
        queued.seeder_count = Some(0);
        queued.is_stalled = true;
        assert!(!is_download_stalled("queued", &queued));
        assert!(!is_download_stalled("paused", &queued));
        assert!(!is_download_stalled("verifying", &queued));
        assert!(!is_download_stalled("unpacking", &queued));

        let mut dl_stalled = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash2",
            "Stalled.Movie.2025",
            "downloading",
        );
        dl_stalled.is_stalled = true;
        dl_stalled.seeder_count = Some(5);
        assert!(is_download_stalled("downloading", &dl_stalled));

        let mut dl_zero_seeds = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash3",
            "NoSeeds.Movie.2025",
            "downloading",
        );
        dl_zero_seeds.is_stalled = false;
        dl_zero_seeds.seeder_count = Some(0);
        assert!(is_download_stalled("downloading", &dl_zero_seeds));

        dl_zero_seeds.download_speed_bps = 1024;
        assert!(!is_download_stalled("downloading", &dl_zero_seeds));
    }

    #[test]
    fn slow_stalled_classifier_hysteresis_eta_and_progress_guard() {
        let mut cfg = crate::settings::AutomationSettings {
            stalled_cleanup_enabled: true,
            min_download_speed_kbps: 50, // 50 KiB/s
            max_download_eta_hours: 24,
            stalled_max_progress_pct: 90,
            ..Default::default()
        };

        let mut item = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            "hash_slow",
            "Slow.Movie.2026",
            "downloading",
        );
        item.progress_pct = 20.0;
        item.seeder_count = Some(3);

        // Below speed floor -> SlowSpeed
        item.download_speed_bps = 10 * 1024;
        assert_eq!(
            classify_slow_or_stalled("downloading", &item, &cfg),
            Some(SlowOrStalledReason::SlowSpeed)
        );
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));

        // Above speed floor, but ETA > 24h -> ExcessiveEta
        item.download_speed_bps = 80 * 1024;
        item.eta_seconds = Some(30 * 3600);
        assert_eq!(
            classify_slow_or_stalled("downloading", &item, &cfg),
            Some(SlowOrStalledReason::ExcessiveEta)
        );
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));

        // Healthy speed + ETA -> recovered
        item.eta_seconds = Some(2 * 3600);
        assert_eq!(classify_slow_or_stalled("downloading", &item, &cfg), None);
        assert!(has_recovered_from_stall("downloading", &item, &cfg));

        // Hysteresis when min_download_speed_kbps == 0: 2 KB/s blip does NOT clear stall timer,
        // while 32 KB/s genuine recovery DOES clear it.
        cfg.min_download_speed_kbps = 0;
        cfg.max_download_eta_hours = 0;
        item.download_speed_bps = 2 * 1024;
        assert!(!has_recovered_from_stall("downloading", &item, &cfg));
        item.download_speed_bps = 32 * 1024;
        assert!(has_recovered_from_stall("downloading", &item, &cfg));

        // Progress guard (>= 90%): protects nearly-complete / private-tracker H&R torrents.
        item.download_speed_bps = 0;
        item.is_stalled = true;
        item.progress_pct = 92.0;
        assert_eq!(classify_slow_or_stalled("downloading", &item, &cfg), None);
        assert!(has_recovered_from_stall("downloading", &item, &cfg));
    }

    #[test]
    fn corrupt_media_error_classifier_targets_ffprobe_and_zero_byte_rejections_only() {
        assert!(is_corrupt_media_import_error(&crate::CoreError::validation(
            "Source file '/dl/fake.mkv': failed ffprobe media verification (corrupt, truncated, or unplayable video)",
            Some("source_path")
        )));
        assert!(is_corrupt_media_import_error(&crate::CoreError::validation(
            "Source file '/dl/empty.mkv' is 0 bytes",
            Some("source_path")
        )));
        assert!(!is_corrupt_media_import_error(&crate::CoreError::validation(
            "Insufficient free disk space on destination",
            Some("destination")
        )));
    }

    #[test]
    fn blackhole_vanish_grace_and_single_file_stem_lookup() {
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::TorrentBlackhole)),
            BLACKHOLE_VANISH_GRACE_SECS
        );
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::UsenetBlackhole)),
            BLACKHOLE_VANISH_GRACE_SECS
        );
        assert_eq!(
            vanish_grace_seconds(Some(DownloadClientType::Qbittorrent)),
            DEFAULT_VANISH_GRACE_SECS
        );

        let mut live_items = HashMap::new();
        live_items.insert(
            (10, "movie.2025.mkv".to_string()),
            make_queue_item(
                "10",
                DownloadClientType::TorrentBlackhole,
                "Movie.2025.mkv",
                "Movie.2025.mkv",
                "completed",
            ),
        );
        // Blackhole single-file output matches tracked stem `Movie.2025` and exact filename.
        assert!(
            find_live_item(
                &live_items,
                10,
                "Movie.2025",
                Some(DownloadClientType::TorrentBlackhole)
            )
            .is_some()
        );
        assert!(
            find_live_item(
                &live_items,
                10,
                "Movie.2025.mkv",
                Some(DownloadClientType::TorrentBlackhole)
            )
            .is_some()
        );
        // Different client id must never match.
        assert!(
            find_live_item(
                &live_items,
                11,
                "Movie.2025",
                Some(DownloadClientType::TorrentBlackhole)
            )
            .is_none()
        );
        // Non-blackhole clients require exact external_id match.
        assert!(
            find_live_item(
                &live_items,
                10,
                "Movie.2025",
                Some(DownloadClientType::Qbittorrent)
            )
            .is_none()
        );
    }

    #[test]
    fn find_matching_external_id_candidates_filters_strictly_by_client_id() {
        let mut live_items = HashMap::new();
        live_items.insert(
            (1, "hash_client_1".to_string()),
            make_queue_item(
                "1",
                DownloadClientType::Qbittorrent,
                "hash_client_1",
                "Shared.Release.2025.1080p",
                "downloading",
            ),
        );
        live_items.insert(
            (2, "hash_client_2".to_string()),
            make_queue_item(
                "2",
                DownloadClientType::Qbittorrent,
                "hash_client_2",
                "Shared.Release.2025.1080p",
                "downloading",
            ),
        );

        let claimed = HashSet::new();
        let c1 = find_matching_external_id_candidates(
            1,
            Some(DownloadClientType::Qbittorrent),
            "Shared.Release.2025.1080p",
            Some("movies"),
            &live_items,
            &claimed,
        );
        assert_eq!(c1.len(), 1);
        assert_eq!(c1[0].external_id, "hash_client_1");

        let c3 = find_matching_external_id_candidates(
            3,
            Some(DownloadClientType::Qbittorrent),
            "Shared.Release.2025.1080p",
            Some("movies"),
            &live_items,
            &claimed,
        );
        assert!(c3.is_empty());
    }

    async fn setup_test_runtime(name: &str) -> (tempfile::TempDir, Arc<AppRuntime>) {
        let name = name.to_string();
        Box::pin(async move {
            let dir = tempfile::TempDir::new().unwrap();
            let db_url = format!("sqlite://{}?mode=rwc", dir.path().join(name).display());
            let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
            let rt = Arc::new(AppRuntime::new(db, Arc::new(SecretKey::ephemeral_for_tests())));
            let mut media_cfg = MediaManagementConfig::preset_trash();
            media_cfg.use_ffprobe = false;
            rt.importer
                .update_media_management_config(media_cfg)
                .await
                .unwrap();
            (dir, rt)
        })
        .await
    }

    #[tokio::test]
    async fn stalled_cleanup_respects_remove_failed_false_and_enqueues_download_failed_notification()
    {
        let (_dir, rt) = setup_test_runtime("stalled_remove_failed.db").await;
        let mut auto_cfg = rt.settings.get_automation().await.unwrap();
        auto_cfg.stalled_cleanup_enabled = true;
        auto_cfg.max_stalled_mins = 10;
        rt.settings.update_automation(auto_cfg).await.unwrap();

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
                    "name": "Stalled.Movie.2025.1080p",
                    "category": "movies",
                    "tags": "",
                    "state": "stalledDL",
                    "size": 1000,
                    "amount_left": 1000,
                    "progress": 0.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "num_seeds": 0,
                    "num_complete": 0,
                    "content_path": "/dl/Stalled.Movie.2025.1080p",
                    "save_path": "/dl"
                },
                {
                    "hash": "cafebabecafebabecafebabecafebabecafebabe",
                    "name": "Queued.Healthy.2025.1080p",
                    "category": "movies",
                    "tags": "",
                    "state": "queuedDL",
                    "size": 1000,
                    "amount_left": 1000,
                    "progress": 0.0,
                    "dlspeed": 0,
                    "eta": 8640000,
                    "num_seeds": 0,
                    "num_complete": 0,
                    "content_path": "/dl/Queued.Healthy.2025.1080p",
                    "save_path": "/dl"
                }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&srv)
            .await;
        // remove_failed = false -> /api/v2/torrents/delete MUST NOT be called!
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(0)
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let old_stalled = (Utc::now() - Duration::minutes(30)).fixed_offset();
        let uri = srv.uri();
        let (stalled_td_id, queued_td_id) = rt
            .db
            .write_tx(|tx| {
                let uri = uri.clone();
                Box::pin(async move {
                    let client = download_clients::ActiveModel {
                        name: Set("qBit NoRemove".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_stalled = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Stalled.Movie.2025.1080p".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        stalled_since: Set(Some(old_stalled)),
                        files_checked: Set(true),
                        grabbed_at: Set(old_stalled),
                        updated_at: Set(old_stalled),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let td_queued = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "cafebabecafebabecafebabecafebabecafebabe".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Queued.Healthy.2025.1080p".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        stalled_since: Set(Some(old_stalled)),
                        files_checked: Set(true),
                        grabbed_at: Set(old_stalled),
                        updated_at: Set(old_stalled),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((td_stalled.id, td_queued.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.failed, 1);

        let stalled_after = tracked_downloads::Entity::find_by_id(stalled_td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stalled_after.state, DownloadState::Failed.as_str());

        // Queued download must remain Queued and have stalled_since cleared!
        let queued_after = tracked_downloads::Entity::find_by_id(queued_td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(queued_after.state, DownloadState::Queued.as_str());
        assert_eq!(queued_after.stalled_since, None);

        // Verify download_failed notification outbox event was enqueued transactionally.
        let notifs = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(notifs.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&notifs[0].payload_json).unwrap();
        assert_eq!(payload["event"], "download_failed");
        assert_eq!(payload["tracked_download_id"], stalled_td_id.to_string());
    }

    #[tokio::test]
    async fn blackhole_cdh_does_not_vanish_after_5m_and_imports_single_file_by_stem() {
        let (dir, rt) = setup_test_runtime("blackhole_cdh.db").await;
        let lib_root = dir.path().join("movies_lib");
        let watch_dir = dir.path().join("bh_watch");
        let completed_dir = dir.path().join("bh_completed");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&completed_dir).unwrap();

        let now = Utc::now().fixed_offset();
        let ten_mins_ago = (Utc::now() - Duration::minutes(10)).fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let watch_str = watch_dir.to_string_lossy().to_string();
        let completed_str = completed_dir.to_string_lossy().to_string();

        let td_id = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let watch_str = watch_str.clone();
                let completed_str = completed_str.clone();
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("Movies".to_string()),
                        media_type: Set("movie".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Inception".to_string()),
                        sort_title: Set("inception".to_string()),
                        year: Set(Some(2010)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Inception (2010)".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let client = download_clients::ActiveModel {
                        name: Set("BH".to_string()),
                        client_type: Set("torrent_blackhole".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(watch_str),
                        seed_relocate_path: Set(Some(completed_str)),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("Inception.2010.1080p.BluRay".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Inception.2010.1080p.BluRay".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(ten_mins_ago),
                        updated_at: Set(ten_mins_ago),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(td.id)
                })
            })
            .await
            .unwrap();

        // Cycle 1: completed folder is empty after 10 minutes (>300s) -> Blackhole MUST NOT mark Removed!
        let s1 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s1.removed, 0);
        let after1 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after1.state, DownloadState::Queued.as_str());

        // Cycle 2: External client drops single-file output `Inception.2010.1080p.BluRay.mkv`.
        let out_file = completed_dir.join("Inception.2010.1080p.BluRay.mkv");
        std::fs::write(&out_file, b"inception-video").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&out_file)
            .unwrap()
            .set_modified(past)
            .unwrap();
        let s2 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s2.imported, 1);
        let after2 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after2.state, DownloadState::Imported.as_str());
    }

    #[tokio::test]
    async fn partial_season_pack_import_failure_releases_succeeded_episode_claims_for_manual_import()
    {
        let (dir, rt) = setup_test_runtime("partial_pack_claims.db").await;
        let lib_root = dir.path().join("tv_lib");
        let watch_dir = dir.path().join("bh_watch");
        let completed_dir = dir.path().join("bh_completed");
        let pack_dir = completed_dir.join("Show.S01.1080p");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&pack_dir).unwrap();

        let e01_src = pack_dir.join("Show.S01E01.1080p.WEB-DL.mkv");
        let e02_src = pack_dir.join("Show.S02E01.1080p.WEB-DL.mkv");
        std::fs::write(&e01_src, b"ep1-bytes").unwrap();
        std::fs::write(&e02_src, b"ep2-bytes").unwrap();
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        for p in [&e01_src, &e02_src] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(past)
                .unwrap();
        }

        // Configure deterministic naming and block Season 02 directory creation with a regular file
        // so S01E01 imports cleanly while S02E01 fails inside `import_file`.
        let mut media_cfg = MediaManagementConfig::preset_trash();
        media_cfg.use_ffprobe = false;
        media_cfg.series_folder_format = "{Series Title}".to_string();
        media_cfg.season_folder_format = "Season {Season:00}".to_string();
        media_cfg.standard_episode_format = "S{Season:00}E{Episode:00}".to_string();
        rt.importer
            .update_media_management_config(media_cfg)
            .await
            .unwrap();

        let show_dir = lib_root.join("Show");
        std::fs::create_dir_all(&show_dir).unwrap();
        let blocking_season_file = show_dir.join("Season 02");
        std::fs::write(&blocking_season_file, b"not-a-directory").unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let watch_str = watch_dir.to_string_lossy().to_string();
        let completed_str = completed_dir.to_string_lossy().to_string();

        let (td_id, target_id, ep1_id, ep2_id) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let watch_str = watch_str.clone();
                let completed_str = completed_str.clone();
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Show".to_string()),
                        sort_title: Set("show".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season1 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let season2 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep1 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("Ep 1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep2 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(season2.id),
                        season_number: Set(2),
                        episode_number: Set(1),
                        title: Set(Some("Ep 2".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Show".to_string()),
                        monitored: Set(true),
                        use_season_folders: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let client = download_clients::ActiveModel {
                        name: Set("BH".to_string()),
                        client_type: Set("torrent_blackhole".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(watch_str),
                        seed_relocate_path: Set(Some(completed_str)),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("Show.S01.1080p".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Show.S01.1080p".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    for eid in [ep1.id, ep2.id] {
                        tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(td.id),
                            episode_id: Set(eid),
                        }
                        .insert(tx)
                        .await?;
                        active_download_claims::ActiveModel {
                            claim_key: Set(format!("target:{}:ep:{eid}", target.id)),
                            tracked_download_id: Set(td.id),
                            created_at: Set(now),
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, crate::error::CoreError>((td.id, target.id, ep1.id, ep2.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.needs_manual, 1);

        // E01 succeeded, so ONLY E02's claim must remain!
        let remaining_claims = active_download_claims::Entity::find()
            .filter(active_download_claims::Column::TrackedDownloadId.eq(td_id))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(remaining_claims.len(), 1);
        assert_eq!(
            remaining_claims[0].claim_key,
            format!("target:{target_id}:ep:{ep2_id}")
        );
        assert_ne!(
            remaining_claims[0].claim_key,
            format!("target:{target_id}:ep:{ep1_id}")
        );

        // Remove the blocking Season 02 file and manually import E02 -> must finish cleanly to Imported!
        std::fs::remove_file(&blocking_season_file).unwrap();
        rt.acquisition
            .manual_import_tracked_download(
                TrackedDownloadId::new(td_id),
                e02_src,
                VersionTargetId::new(target_id),
                vec![EpisodeId::new(ep2_id)],
            )
            .await
            .unwrap();

        let td_after = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(td_after.state, DownloadState::Imported.as_str());
    }

    #[tokio::test]
    async fn completed_torrent_import_enqueues_single_cross_seed_with_info_hash_and_upgrade_refresh_event()
    {
        let (dir, rt) = setup_test_runtime("cross_seed_and_upgrade.db").await;
        let mut auto_cfg = rt.settings.get_automation().await.unwrap();
        auto_cfg.cross_seed_webhook_url = Some("http://127.0.0.1:2468/api/webhook".to_string());
        rt.settings.update_automation(auto_cfg).await.unwrap();

        let lib_root = dir.path().join("movies_lib");
        let dl_dir = dir.path().join("dl_movie");
        std::fs::create_dir_all(&lib_root).unwrap();
        std::fs::create_dir_all(&dl_dir).unwrap();
        let src_v1 = dl_dir.join("Matrix.1999.720p.WEB-DL.mkv");
        let src_v2 = dl_dir.join("Matrix.1999.2160p.REMUX.mkv");
        std::fs::write(&src_v1, b"v1-bytes").unwrap();
        std::fs::write(&src_v2, b"v2-bytes").unwrap();

        let srv = MockServer::start().await;
        let v2_str = src_v2.to_string_lossy().to_string();
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Matrix.1999.2160p.REMUX",
                    "category": "movies",
                    "tags": "",
                    "state": "stoppedUP",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "eta": 0,
                    "ratio": 2.0,
                    "seeding_time": 3600,
                    "num_seeds": 10,
                    "num_complete": 10,
                    "content_path": v2_str,
                    "save_path": dl_dir.to_string_lossy().to_string()
                }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let uri = srv.uri();
        let (target_id, td_id) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let uri = uri.clone();
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("Movies".to_string()),
                        media_type: Set("movie".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Matrix".to_string()),
                        sort_title: Set("matrix".to_string()),
                        year: Set(Some(1999)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("Matrix (1999)".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let client = download_clients::ActiveModel {
                        name: Set("qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(target.id)),
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some(
                            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
                        )),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Matrix.1999.2160p.REMUX".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        files_checked: Set(true),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>((target.id, td.id))
                })
            })
            .await
            .unwrap();

        // First import v1 directly (so v2 via CDH will be an upgrade) and verify import_flow
        // does NOT enqueue any broken empty-infoHash cross-seed outbox row.
        rt.importer
            .import_file(crate::importer::ImportFileRequest {
                source_path: src_v1,
                version_target_id: VersionTargetId::new(target_id),
                episode_ids: Vec::new(),
                mode: crate::importer::ImportMode::Copy,
                replace_existing: true,
                tracked_download_id: None,
                source_title: Some("Matrix.1999.720p.WEB-DL".to_string()),
                protocol: Some(DownloadProtocol::Torrent),
                indexer_name: None,
                download_client_name: None,
            })
            .await
            .unwrap();

        let cs_after_v1 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_CROSS_SEED_WEBHOOK))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert!(
            cs_after_v1.is_empty(),
            "import_flow must not enqueue per-file empty-infoHash cross-seed events"
        );

        let refresh_after_v1 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(refresh_after_v1.len(), 1);
        let p_v1: serde_json::Value =
            serde_json::from_str(&refresh_after_v1[0].payload_json).unwrap();
        assert_eq!(p_v1["event"], "import");

        // Clear v1 outbox rows so we cleanly inspect v2 upgrade outbox rows.
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    outbox_events::Entity::delete_many().exec(tx).await?;
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();

        // Now run CDH to import v2 as an upgrade!
        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.imported, 1);

        let td_after = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(td_after.state, DownloadState::Imported.as_str());

        let cs_events = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_CROSS_SEED_WEBHOOK))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(cs_events.len(), 1);
        let cs_payload: serde_json::Value =
            serde_json::from_str(&cs_events[0].payload_json).unwrap();
        assert_eq!(
            cs_payload["info_hash"],
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );

        let refresh_v2 = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(refresh_v2.len(), 1);
        let p_v2: serde_json::Value = serde_json::from_str(&refresh_v2[0].payload_json).unwrap();
        assert_eq!(p_v2["event"], "upgrade");
    }

    #[tokio::test]
    async fn try_trigger_fallback_search_scopes_season_pack_to_single_season_and_marks_delayed_fallback()
    {
        let (dir, rt) = setup_test_runtime("fallback_season_scope.db").await;
        let lib_root = dir.path().join("tv_lib");
        std::fs::create_dir_all(&lib_root).unwrap();

        // Mock Torznab indexer asserting that `season=2` is passed (NOT unscoped whole-series search).
        let idx_srv = MockServer::start().await;
        let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>TestShow.S02.1080p.WEB-DL.DDP5.1.H264-ALT</title>
      <guid>guid-s02-alt</guid>
      <link>magnet:?xt=urn:btih:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb</link>
      <pubDate>Sun, 14 Dec 2026 00:00:00 +0000</pubDate>
      <size>4294967296</size>
      <torznab:attr name="seeders" value="25"/>
      <torznab:attr name="infohash" value="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"/>
    </item>
  </channel>
</rss>"#;
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(query_param("season", "2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/xml")
                    .set_body_string(rss_xml),
            )
            .expect(1..)
            .mount(&idx_srv)
            .await;

        let qp = rt
            .quality
            .create_profile(crate::quality::SaveQualityProfileInput {
                default_label: None,
                name: "1080p Fallback".to_string(),
                media_type: marquee_domain::VirtualMediaType::Series,
                language: "any".to_string(),
                mode: marquee_domain::ProfileMode::Advanced,
                upgrade_allowed: true,
                cutoff_quality: "WEBDL-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: vec![
                    marquee_domain::quality::QualityTierConfig {
                        name: "WEBDL-1080p".to_string(),
                        allowed: true,
                        min_mb_per_min: None,
                        max_mb_per_min: None,
                        preferred_mb_per_min: None,
                        group: None,
                    },
                    marquee_domain::quality::QualityTierConfig {
                        name: "Bluray-1080p".to_string(),
                        allowed: true,
                        min_mb_per_min: None,
                        max_mb_per_min: None,
                        preferred_mb_per_min: None,
                        group: None,
                    },
                ],
                format_scores: std::collections::BTreeMap::new(),
                simple_config: None,
            })
            .await
            .unwrap();

        let now = Utc::now().fixed_offset();
        let lib_root_str = lib_root.to_string_lossy().to_string();
        let idx_uri = idx_srv.uri();
        let qp_id = qp.id.as_i64();

        let (lib_id, rf_id, media_id, ep_ids) = rt
            .db
            .write_tx(|tx| {
                let lib_root_str = lib_root_str.clone();
                let idx_uri = idx_uri.clone();
                Box::pin(async move {
                    // Delay profile that holds torrent grabs for 60m so fallback creates a delayed grab!
                    delay_profiles::Entity::delete_many().exec(tx).await?;
                    delay_profiles::ActiveModel {
                        name: Set("Hold Torrents".to_string()),
                        priority: Set(1),
                        enabled: Set(true),
                        is_default: Set(true),
                        preferred_protocol: Set("usenet".to_string()),
                        usenet_delay_mins: Set(0),
                        torrent_delay_mins: Set(60),
                        fallback_protocol_delay_mins: Set(0),
                        min_usenet_age_mins: Set(0),
                        bypass_if_highest_quality: Set(false),
                        bypass_if_above_cf_score: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    indexers::ActiveModel {
                        name: Set("MockTorznab".to_string()),
                        protocol: Set("torznab".to_string()),
                        base_url: Set(idx_uri),
                        categories_json: Set("[5000]".to_string()),
                        enabled: Set(true),
                        enable_rss: Set(true),
                        enable_interactive_search: Set(true),
                        enable_automatic_search: Set(true),
                        priority: Set(1),
                        rate_limit_per_min: Set(60),
                        minimum_seeders: Set(1),
                        use_proxy: Set(false),
                        api_path: Set("/api".to_string()),
                        allow_insecure_tls: Set(false),
                        freeleech_mode: Set("none".to_string()),
                        skip_stalled_strikes: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    download_clients::ActiveModel {
                        name: Set("Dummy qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set("http://127.0.0.1:9".to_string()),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set(lib_root_str),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("TestShow".to_string()),
                        sort_title: Set("testshow".to_string()),
                        year: Set(Some(2024)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s1 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("S1E1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2e1 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s2.id),
                        season_number: Set(2),
                        episode_number: Set(1),
                        title: Set(Some("S2E1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2e2 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s2.id),
                        season_number: Set(2),
                        episode_number: Set(2),
                        title: Set(Some("S2E2".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;

                    Ok::<_, crate::error::CoreError>((
                        lib.id,
                        rf.id,
                        media.id,
                        vec![EpisodeId::new(s2e1.id), EpisodeId::new(s2e2.id)],
                    ))
                })
            })
            .await
            .unwrap();

        let target = rt
            .targets
            .create_target(crate::targets::CreateVersionTargetInput {
                media_item_id: marquee_domain::MediaItemId::new(media_id),
                library_id: marquee_domain::LibraryId::new(lib_id),
                root_folder_id: marquee_domain::RootFolderId::new(rf_id),
                label: "Default".to_string(),
                folder_path: "TestShow".to_string(),
                quality_profile_id: Some(marquee_domain::QualityProfileId::new(qp_id)),
                monitored: true,
                monitor_preset: marquee_domain::MonitorPreset::All,
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: None,
                preferred_language: None,
                minimum_availability: marquee_domain::MinimumAvailability::Released,
                use_season_folders: true,
                source_kind: marquee_domain::SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
                inherit_library_default_tags: None,
            })
            .await
            .unwrap();
        let target_id = target.summary.id.as_i64();

        let td_row = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media_id)),
                        version_target_id: Set(Some(target_id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("TestShow.S02.1080p.WEB-DL-BAD".to_string()),
                        state: Set(DownloadState::Failed.as_str().to_string()),
                        fallback_triggered: Set(false),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(td)
                })
            })
            .await
            .unwrap();

        let mut summary = CdhCycleSummary::default();
        let queued = rt
            .acquisition
            .queue_fallback_search_if_eligible(&td_row, &ep_ids, &mut summary)
            .await;
        assert!(queued);
        assert_eq!(summary.fallback_searches.len(), 1);
        let spec = summary.fallback_searches[0];
        assert_eq!(spec.version_target_id.as_i64(), target_id);
        assert_eq!(spec.season, Some(2));
        assert_eq!(spec.episode, None);

        let td_after = tracked_downloads::Entity::find_by_id(td_row.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(td_after.fallback_triggered);

        // Execute the scoped search just as TargetSearchJobHandler does on QueueClass::ExternalApi.
        rt.acquisition
            .auto_search_and_grab_detailed(spec.version_target_id, spec.season, spec.episode)
            .await
            .unwrap();

        let delayed_rows = pending_delayed_grabs::Entity::find()
            .filter(pending_delayed_grabs::Column::VersionTargetId.eq(target_id))
            .all(rt.db.read().conn())
            .await
            .unwrap();
        assert_eq!(delayed_rows.len(), 1);
        assert!(
            !delayed_rows[0].fallback_triggered,
            "async fallback retry grab starts fresh so the 3-in-2h rolling cap governs further retries"
        );
    }

    #[tokio::test]
    async fn queue_fallback_search_caps_at_three_retries_per_episode_in_two_hours() {
        let (_dir, rt) = setup_test_runtime("fallback_cap.db").await;
        let now = Utc::now().fixed_offset();
        let (target_id, ep1_id, ep2_id) = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set("/tmp/tv_cap".to_string()),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("CapShow".to_string()),
                        sort_title: Set("capshow".to_string()),
                        year: Set(Some(2025)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s1 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(1),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep1 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s1.id),
                        season_number: Set(1),
                        episode_number: Set(1),
                        title: Set(Some("E1".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep2 = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s1.id),
                        season_number: Set(1),
                        episode_number: Set(2),
                        title: Set(Some("E2".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("CapShow".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>((target.id, ep1.id, ep2.id))
                })
            })
            .await
            .unwrap();

        let make_failed_td = |ep_id: i64, idx: i32| {
            let db = rt.db.clone();
            async move {
                db.write_tx(|tx| {
                    Box::pin(async move {
                        let td = tracked_downloads::ActiveModel {
                            version_target_id: Set(Some(target_id)),
                            protocol: Set("usenet".to_string()),
                            release_title: Set(format!("CapShow.S01E01.Attempt{idx}")),
                            state: Set(DownloadState::Failed.as_str().to_string()),
                            fallback_triggered: Set(false),
                            grabbed_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        marquee_db::entities::tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(td.id),
                            episode_id: Set(ep_id),
                        }
                        .insert(tx)
                        .await?;
                        Ok::<_, crate::error::CoreError>(td)
                    })
                })
                .await
                .unwrap()
            }
        };

        for i in 1..=3 {
            let td = make_failed_td(ep1_id, i).await;
            let mut cycle_summary = CdhCycleSummary::default();
            assert!(
                rt.acquisition
                    .queue_fallback_search_if_eligible(
                        &td,
                        &[EpisodeId::new(ep1_id)],
                        &mut cycle_summary
                    )
                    .await,
                "attempt {i} for ep1 should queue fallback"
            );
        }
        let mut summary = CdhCycleSummary::default();
        let td4 = make_failed_td(ep1_id, 4).await;
        assert!(
            !rt.acquisition
                .queue_fallback_search_if_eligible(&td4, &[EpisodeId::new(ep1_id)], &mut summary)
                .await,
            "4th failure within 2h for ep1 must be suppressed"
        );
        // Different episode on the same target is still eligible.
        let td_ep2 = make_failed_td(ep2_id, 1).await;
        assert!(
            rt.acquisition
                .queue_fallback_search_if_eligible(
                    &td_ep2,
                    &[EpisodeId::new(ep2_id)],
                    &mut summary
                )
                .await,
            "different episode must not be blocked by ep1 retry cap"
        );
    }

    #[tokio::test]
    async fn mark_tracked_download_failed_removes_from_client_and_returns_episode_scope() {
        let (_dir, rt) = setup_test_runtime("mark_failed_remove.db").await;
        let qbit_srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&qbit_srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .expect(1)
            .mount(&qbit_srv)
            .await;

        let now = Utc::now().fixed_offset();
        let qbit_uri = qbit_srv.uri();
        let (td_id, ep_id) = rt
            .db
            .write_tx(|tx| {
                let qbit_uri = qbit_uri.clone();
                Box::pin(async move {
                    let lib = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set("/tmp/tv_mf".to_string()),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let media = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("MFShow".to_string()),
                        sort_title: Set("mfshow".to_string()),
                        year: Set(Some(2025)),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let s2 = seasons::ActiveModel {
                        media_item_id: Set(media.id),
                        season_number: Set(2),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(media.id),
                        season_id: Set(s2.id),
                        season_number: Set(2),
                        episode_number: Set(5),
                        title: Set(Some("Five".to_string())),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(media.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("Default".to_string()),
                        folder_path: Set("MFShow".to_string()),
                        monitored: Set(true),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dc = download_clients::ActiveModel {
                        name: Set("QbitMF".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(qbit_uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        client_id: Set(Some(dc.id)),
                        external_id: Set(Some("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee".to_string())),
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(target.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("MFShow.S02E05.1080p.WEB-DL".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    marquee_db::entities::tracked_download_episodes::ActiveModel {
                        tracked_download_id: Set(td.id),
                        episode_id: Set(ep.id),
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>((td.id, ep.id))
                })
            })
            .await
            .unwrap();

        let res = rt
            .acquisition
            .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(td_id), true)
            .await
            .unwrap();
        assert_eq!(res.episode_ids, vec![EpisodeId::new(ep_id)]);
        assert_eq!(res.season_number, Some(2));
        assert_eq!(res.episode_number, Some(5));
    }

    #[test]
    fn find_live_item_matches_v2_64char_and_40char_truncated_hashes() {
        let v2_full = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let v2_prefix40 = &v2_full[..40];

        let mut map40 = HashMap::new();
        let item = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            v2_prefix40,
            "V2.Movie.2025",
            "downloading",
        );
        map40.insert((1, v2_prefix40.to_string()), item);
        assert!(
            find_live_item(
                &map40,
                1,
                v2_full,
                Some(DownloadClientType::Qbittorrent)
            )
            .is_some()
        );

        let mut map64 = HashMap::new();
        let item64 = make_queue_item(
            "1",
            DownloadClientType::Qbittorrent,
            v2_full,
            "V2.Movie.2025",
            "downloading",
        );
        map64.insert((1, v2_full.to_string()), item64);
        assert!(
            find_live_item(
                &map64,
                1,
                v2_prefix40,
                Some(DownloadClientType::Qbittorrent)
            )
            .is_some()
        );
    }

    #[tokio::test]
    async fn unpack_wait_window_preserves_retry_count_and_escalates_after_45_minutes() {
        use super::super::CdhCycleSummary;
        use super::super::transitions::UNPACK_WAIT_STATUS_PREFIX;
        use crate::error::CoreError;

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("unpack_wait.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
        let now = Utc::now().fixed_offset();

        let td = db
            .write_tx(|tx| {
                Box::pin(async move {
                    let row = tracked_downloads::ActiveModel {
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Big.4K.Remux.2025".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        retry_count: Set(0),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(row)
                })
            })
            .await
            .unwrap();

        let mut summary = CdhCycleSummary::default();
        // Cycle 1: first-seen unpack marker sets status_message without incrementing retry_count.
        assert!(
            rt.acquisition
                .record_unpack_wait(&td, DownloadState::Downloading, &mut summary)
                .await
                .unwrap()
        );
        let after1 = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after1.state, DownloadState::Downloading.as_str());
        assert_eq!(after1.retry_count, 0);
        assert!(
            after1
                .status_message
                .as_deref()
                .is_some_and(|m| m.starts_with(UNPACK_WAIT_STATUS_PREFIX))
        );
        assert_eq!(summary.needs_manual, 0);

        // Cycle 2..5 (within 45m): still waiting, retry_count stays 0, updated_at preserved.
        for _ in 0..4 {
            assert!(
                !rt.acquisition
                    .record_unpack_wait(&after1, DownloadState::Downloading, &mut summary)
                    .await
                    .unwrap()
            );
        }
        let after_wait = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_wait.state, DownloadState::Downloading.as_str());
        assert_eq!(after_wait.retry_count, 0);
        assert_eq!(after_wait.updated_at, after1.updated_at);

        // Simulate 46 minutes elapsed since first unpack detection -> escalates to NeedsManualImport.
        let mut expired = after_wait;
        expired.updated_at = (Utc::now() - Duration::minutes(46)).fixed_offset();
        assert!(
            rt.acquisition
                .record_unpack_wait(&expired, DownloadState::Downloading, &mut summary)
                .await
                .unwrap()
        );
        let final_row = tracked_downloads::Entity::find_by_id(td.id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_row.state, DownloadState::NeedsManualImport.as_str());
        assert_eq!(final_row.retry_count, 0);
        assert_eq!(summary.needs_manual, 1);
    }

    #[tokio::test]
    async fn client_moving_does_not_enter_relocating_and_auto_blocklist_setting_is_honored() {
        use marquee_db::entities::download_blocklist;
        use crate::error::CoreError;
        use crate::settings::{AutomationSettings, CONFIG_KEY_AUTOMATION};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let dir = tempfile::TempDir::new().unwrap();
        let db_url = format!(
            "sqlite://{}?mode=rwc",
            dir.path().join("moving_blocklist.db").display()
        );
        let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
        let rt = AppRuntime::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));

        // Disable auto_blocklist_on_failure in AutomationSettings
        let auto = AutomationSettings {
            auto_blocklist_on_failure: false,
            ..AutomationSettings::default()
        };
        rt.config_store
            .set_json(CONFIG_KEY_AUTOMATION, &auto, 1)
            .await
            .unwrap();

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "hash": "1111111111111111111111111111111111111111",
                    "name": "Moving.Release.2025",
                    "state": "moving",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "content_path": "/downloads/Moving.Release.2025"
                },
                {
                    "hash": "2222222222222222222222222222222222222222",
                    "name": "Failed.Release.2025",
                    "state": "error",
                    "size": 1000,
                    "amount_left": 500,
                    "progress": 0.5,
                    "content_path": "/downloads/Failed.Release.2025"
                }
            ])))
            .mount(&srv)
            .await;

        let now = Utc::now().fixed_offset();
        let base_url = srv.uri();
        let (td_moving_id, td_failed_id) = db
            .write_tx(|tx| {
                let base_url = base_url.clone();
                Box::pin(async move {
                    let client = download_clients::ActiveModel {
                        name: Set("qBit".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(base_url),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td_moving = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("1111111111111111111111111111111111111111".into())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Moving.Release.2025".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td_failed = tracked_downloads::ActiveModel {
                        client_id: Set(Some(client.id)),
                        external_id: Set(Some("2222222222222222222222222222222222222222".into())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Failed.Release.2025".to_string()),
                        state: Set(DownloadState::Downloading.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>((td_moving.id, td_failed.id))
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.failed, 1);

        let moving_after = tracked_downloads::Entity::find_by_id(td_moving_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            moving_after.state,
            DownloadState::Downloading.as_str(),
            "client-initiated moving must stay in Downloading and never enter Relocating"
        );

        let failed_after = tracked_downloads::Entity::find_by_id(td_failed_id)
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed_after.state, DownloadState::Failed.as_str());

        let blocklist_rows = download_blocklist::Entity::find()
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(
            blocklist_rows.is_empty(),
            "auto_blocklist_on_failure=false must prevent auto-blocklisting failed downloads"
        );
    }

    #[test]
    fn secondary_usenet_slot_at_zero_speed_is_not_flagged_while_client_downloads() {
        let cfg = crate::settings::AutomationSettings {
            stalled_cleanup_enabled: true,
            min_download_speed_kbps: 100,
            max_stalled_mins: 5,
            ..Default::default()
        };
        let mut item = make_queue_item(
            "10",
            DownloadClientType::Sabnzbd,
            "nzo_2",
            "Show.S01E02.1080p",
            "downloading",
        );
        item.protocol = DownloadProtocol::Usenet;
        item.download_speed_bps = 0;
        item.progress_pct = 10.0;
        item.is_stalled = false;
        item.seeder_count = None;

        // Without active sibling speed, 0 B/s < 100 KB/s triggers SlowSpeed.
        assert_eq!(
            crate::acquisition::cdh::hygiene::classify_slow_or_stalled_with_client_state(
                "downloading",
                &item,
                &cfg,
                false,
            ),
            Some(crate::acquisition::cdh::hygiene::SlowOrStalledReason::SlowSpeed)
        );
        // With another slot on the same Usenet client actively downloading, skip eviction.
        assert_eq!(
            crate::acquisition::cdh::hygiene::classify_slow_or_stalled_with_client_state(
                "downloading",
                &item,
                &cfg,
                true,
            ),
            None
        );
        assert!(
            crate::acquisition::cdh::hygiene::has_recovered_from_stall_with_client_state(
                "downloading",
                &item,
                &cfg,
                true,
            )
        );
    }

    #[tokio::test]
    async fn list_queue_surfaces_needs_manual_and_blackhole_queued_rows() {
        let (dir, rt) = setup_test_runtime("list_queue_synth.db").await;
        let watch_dir = dir.path().join("bh_watch");
        let completed_dir = dir.path().join("bh_completed");
        std::fs::create_dir_all(&watch_dir).unwrap();
        std::fs::create_dir_all(&completed_dir).unwrap();
        let now = Utc::now().fixed_offset();
        let watch_str = watch_dir.to_string_lossy().to_string();
        let comp_str = completed_dir.to_string_lossy().to_string();

        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let bh = download_clients::ActiveModel {
                        name: Set("BH".to_string()),
                        client_type: Set("torrent_blackhole".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(watch_str),
                        seed_relocate_path: Set(Some(comp_str)),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(false),
                        remove_failed: Set(false),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    tracked_downloads::ActiveModel {
                        client_id: Set(Some(bh.id)),
                        external_id: Set(Some("Pending.Watch.Job".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Pending.Watch.Job.1080p".to_string()),
                        state: Set(DownloadState::Queued.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    tracked_downloads::ActiveModel {
                        client_id: Set(Some(bh.id)),
                        external_id: Set(Some("Manual.Import.Job".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Manual.Import.Job.1080p".to_string()),
                        state: Set(DownloadState::NeedsManualImport.as_str().to_string()),
                        status_message: Set(Some("Needs episode mapping".to_string())),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();

        let queue = rt.acquisition.list_queue().await.unwrap();
        assert_eq!(queue.len(), 2);
        let pending = queue
            .iter()
            .find(|e| e.item.title == "Pending.Watch.Job.1080p")
            .expect("pending blackhole row must appear in list_queue");
        assert_eq!(pending.item.status, "queued");
        let manual = queue
            .iter()
            .find(|e| e.item.title == "Manual.Import.Job.1080p")
            .expect("NeedsManualImport row must appear in list_queue");
        assert_eq!(manual.item.status, "completed");
        assert_eq!(manual.item.progress_pct, 100.0);
        assert_eq!(
            manual.item.error_message.as_deref(),
            Some("Needs episode mapping")
        );
    }

    #[tokio::test]
    async fn cross_seed_sibling_protects_shared_payload_and_disjoint_torrent_deletes_files() {
        let (dir, rt) = setup_test_runtime("cross_seed_payload.db").await;
        let qbit_srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&qbit_srv)
            .await;

        let shared_dir = dir.path().join("downloads/movies/Movie.2026.1080p-FLUX");
        let solo_dir = dir.path().join("downloads/movies/Other.Movie.2026.1080p");
        std::fs::create_dir_all(&shared_dir).unwrap();
        std::fs::create_dir_all(&solo_dir).unwrap();
        let shared_str = shared_dir.to_string_lossy().to_string();
        let solo_str = solo_dir.to_string_lossy().to_string();

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Movie.2026.1080p-FLUX",
                    "category": "movies",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 5.0,
                    "seeding_time": 9999,
                    "content_path": shared_str,
                    "save_path": dir.path().join("downloads/movies").to_string_lossy().to_string()
                },
                {
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Movie.2026.1080p-FLUX",
                    "category": "cross-seed",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 0.1,
                    "seeding_time": 60,
                    "content_path": shared_str,
                    "save_path": dir.path().join("downloads/movies").to_string_lossy().to_string()
                },
                {
                    "hash": "cccccccccccccccccccccccccccccccccccccccc",
                    "name": "Other.Movie.2026.1080p",
                    "category": "movies",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 5.0,
                    "seeding_time": 9999,
                    "content_path": solo_str,
                    "save_path": dir.path().join("downloads/movies").to_string_lossy().to_string()
                }
            ])))
            .mount(&qbit_srv)
            .await;

        let delete_calls: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let dc_capture = std::sync::Arc::clone(&delete_calls);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(move |req: &wiremock::Request| {
                dc_capture
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&req.body).to_string());
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .mount(&qbit_srv)
            .await;

        let mut cfg = crate::settings::AutomationSettings {
            default_seed_ratio_limit: Some(1.0),
            ..Default::default()
        };
        cfg.default_seed_time_limit_mins = None;
        rt.settings.update_automation(cfg).await.unwrap();

        let now = Utc::now().fixed_offset();
        let qbit_uri = qbit_srv.uri();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let dc = download_clients::ActiveModel {
                        name: Set("qBit XSeed".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(qbit_uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    for (hash, title) in [
                        ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "Movie.2026.1080p-FLUX"),
                        ("cccccccccccccccccccccccccccccccccccccccc", "Other.Movie.2026.1080p"),
                    ] {
                        tracked_downloads::ActiveModel {
                            client_id: Set(Some(dc.id)),
                            external_id: Set(Some(hash.to_string())),
                            protocol: Set("torrent".to_string()),
                            release_title: Set(title.to_string()),
                            state: Set(DownloadState::ImportedSeeding.as_str().to_string()),
                            grabbed_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                    }
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();

        let summary = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(summary.seeding_completed, 2);

        let bodies = delete_calls.lock().unwrap().clone();
        assert_eq!(bodies.len(), 2, "got {bodies:?}");
        let shared_body = bodies
            .iter()
            .find(|b| b.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"))
            .expect("shared torrent deleted");
        assert!(
            shared_body.contains("deleteFiles=false"),
            "cross-seed sibling must force deleteFiles=false, got {shared_body}"
        );
        let solo_body = bodies
            .iter()
            .find(|b| b.contains("cccccccccccccccccccccccccccccccccccccccc"))
            .expect("solo torrent deleted");
        assert!(
            solo_body.contains("deleteFiles=true"),
            "unrelated torrent must use deleteFiles=true, got {solo_body}"
        );
    }

    #[tokio::test]
    async fn shared_root_nosubfolder_compares_file_lists_without_false_positive() {
        let (dir, rt) = setup_test_runtime("shared_root_nosub.db").await;
        let qbit_srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&qbit_srv)
            .await;

        let dl_root = dir.path().join("downloads");
        std::fs::create_dir_all(&dl_root).unwrap();
        let dl_root_str = dl_root.to_string_lossy().to_string();
        let movie_a = dl_root.join("Movie.A.mkv").to_string_lossy().to_string();

        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Movie.A.mkv",
                    "category": "movies",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 5.0,
                    "seeding_time": 9999,
                    "content_path": movie_a,
                    "save_path": dl_root_str
                },
                {
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Movie.B.mkv",
                    "category": "movies",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 0.1,
                    "seeding_time": 10,
                    "content_path": dl_root_str,
                    "save_path": dl_root_str
                }
            ])))
            .mount(&qbit_srv)
            .await;

        // Disjoint file list on the NoSubfolder sibling.
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "name": "Movie.B.mkv", "size": 1000 }
            ])))
            .mount(&qbit_srv)
            .await;

        let delete_calls: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let dc_capture = std::sync::Arc::clone(&delete_calls);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(move |req: &wiremock::Request| {
                dc_capture
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&req.body).to_string());
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .mount(&qbit_srv)
            .await;

        rt.settings
            .update_automation(crate::settings::AutomationSettings {
                default_seed_ratio_limit: Some(1.0),
                ..Default::default()
            })
            .await
            .unwrap();

        let now = Utc::now().fixed_offset();
        let qbit_uri = qbit_srv.uri();
        let (dc_id, td_id) = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let dc = download_clients::ActiveModel {
                        name: Set("qBit Flat".to_string()),
                        client_type: Set("qbittorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(qbit_uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        client_id: Set(Some(dc.id)),
                        external_id: Set(Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Movie.A.mkv".to_string()),
                        state: Set(DownloadState::ImportedSeeding.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>((dc.id, td.id))
                })
            })
            .await
            .unwrap();

        rt.acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        let bodies = delete_calls.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1);
        assert!(
            bodies[0].contains("deleteFiles=true"),
            "disjoint NoSubfolder sibling must not block deleteFiles=true, got {}",
            bodies[0]
        );

        // Now verify overlapping file list on the NoSubfolder sibling forces deleteFiles=false.
        let srv_overlap = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/auth/login"))
            .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
            .mount(&srv_overlap)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "name": "Movie.A.mkv",
                    "category": "movies",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 5.0,
                    "seeding_time": 9999,
                    "content_path": movie_a,
                    "save_path": dl_root_str
                },
                {
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "name": "Movie.A.CrossSeed",
                    "category": "cross-seed",
                    "state": "uploading",
                    "size": 1000,
                    "amount_left": 0,
                    "progress": 1.0,
                    "dlspeed": 0,
                    "ratio": 0.1,
                    "seeding_time": 10,
                    "content_path": dl_root_str,
                    "save_path": dl_root_str
                }
            ])))
            .mount(&srv_overlap)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/torrents/files"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "name": "Movie.A.mkv", "size": 1000 }
            ])))
            .mount(&srv_overlap)
            .await;
        let overlap_deletes: std::sync::Arc<std::sync::Mutex<Vec<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let od_cap = std::sync::Arc::clone(&overlap_deletes);
        Mock::given(method("POST"))
            .and(path("/api/v2/torrents/delete"))
            .respond_with(move |req: &wiremock::Request| {
                od_cap
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&req.body).to_string());
                ResponseTemplate::new(200).set_body_string("Ok.")
            })
            .mount(&srv_overlap)
            .await;

        let overlap_uri = srv_overlap.uri();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    download_clients::Entity::update_many()
                        .col_expr(
                            download_clients::Column::BaseUrl,
                            sea_orm::sea_query::Expr::value(overlap_uri),
                        )
                        .filter(download_clients::Column::Id.eq(dc_id))
                        .exec(tx)
                        .await?;
                    tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::State,
                            sea_orm::sea_query::Expr::value(DownloadState::ImportedSeeding.as_str()),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();
        rt.acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        let obodies = overlap_deletes.lock().unwrap().clone();
        assert_eq!(obodies.len(), 1);
        assert!(
            obodies[0].contains("deleteFiles=false"),
            "overlapping NoSubfolder sibling must force deleteFiles=false, got {}",
            obodies[0]
        );
    }

    #[tokio::test]
    async fn dead_tracker_reaper_grace_recovery_reap_and_rtorrent_cross_seed_preservation() {
        let (dir, rt) = setup_test_runtime("dead_tracker_reaper.db").await;
        let payload_dir = dir.path().join("downloads/Trumped.Shared.2026");
        std::fs::create_dir_all(&payload_dir).unwrap();
        let payload_file = payload_dir.join("Trumped.Shared.2026.mkv");
        std::fs::write(&payload_file, b"video").unwrap();
        let payload_str = payload_dir.to_string_lossy().to_string();

        let rt_srv = MockServer::start().await;
        let dead_phase = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(1));
        let phase_c = std::sync::Arc::clone(&dead_phase);
        let payload_c = payload_str.clone();
        Mock::given(method("POST"))
            .and(path("/RPC2"))
            .respond_with(move |req: &wiremock::Request| {
                let body = String::from_utf8_lossy(&req.body);
                if body.contains("d.multicall2") {
                    let msg = match phase_c.load(std::sync::atomic::Ordering::SeqCst) {
                        1 | 3 => "Tracker: [Torrent has been trumped]",
                        _ => "",
                    };
                    let xml = format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<methodResponse><params><param><value><array><data>
  <value><array><data>
    <value><string>AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA</string></value>
    <value><string>Trumped.Shared.2026</string></value>
    <value><string>movies</string></value>
    <value><i8>1000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>100</i8></value>
    <value><i8>1</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>{payload_c}</string></value>
    <value><string>{msg}</string></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1</i8></value>
  </data></array></value>
  <value><array><data>
    <value><string>BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB</string></value>
    <value><string>Trumped.Shared.2026</string></value>
    <value><string>cross-seed</string></value>
    <value><i8>1000</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>100</i8></value>
    <value><i8>1</i8></value>
    <value><i8>1</i8></value>
    <value><string>/downloads</string></value>
    <value><string>{payload_c}</string></value>
    <value><string /></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>0</i8></value>
    <value><i8>1</i8></value>
  </data></array></value>
</data></array></value></param></params></methodResponse>"#
                    );
                    ResponseTemplate::new(200).set_body_string(xml)
                } else if body.contains("d.message") {
                    let msg = match phase_c.load(std::sync::atomic::Ordering::SeqCst) {
                        1 | 3 => "Tracker: [Torrent has been trumped]",
                        _ => "",
                    };
                    ResponseTemplate::new(200).set_body_string(format!(
                        r#"<?xml version="1.0"?><methodResponse><params><param><value><string>{msg}</string></value></param></params></methodResponse>"#
                    ))
                } else if body.contains("t.multicall") {
                    let (failed, success) = match phase_c.load(std::sync::atomic::Ordering::SeqCst) {
                        1 | 3 => (3, 0),
                        _ => (0, 10),
                    };
                    ResponseTemplate::new(200).set_body_string(format!(
                        r#"<?xml version="1.0"?><methodResponse><params><param><value><array><data><value><array><data><value><i8>1</i8></value><value><i8>{failed}</i8></value><value><i8>{success}</i8></value></data></array></value></data></array></value></param></params></methodResponse>"#
                    ))
                } else {
                    ResponseTemplate::new(200).set_body_string(
                        r#"<?xml version="1.0"?><methodResponse><params><param><value><int>0</int></value></param></params></methodResponse>"#,
                    )
                }
            })
            .mount(&rt_srv)
            .await;

        rt.settings
            .update_automation(crate::settings::AutomationSettings {
                default_seed_ratio_limit: Some(5.0),
                reap_dead_tracker_seeds: true,
                dead_tracker_grace_mins: 30,
                ..Default::default()
            })
            .await
            .unwrap();

        let now = Utc::now().fixed_offset();
        let rt_uri = format!("{}/RPC2", rt_srv.uri());
        let td_id = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let dc = download_clients::ActiveModel {
                        name: Set("rTorrent Reaper".to_string()),
                        client_type: Set("rtorrent".to_string()),
                        protocol: Set("torrent".to_string()),
                        base_url: Set(rt_uri),
                        priority: Set(1),
                        enabled: Set(true),
                        remove_completed: Set(true),
                        remove_failed: Set(true),
                        add_paused: Set(false),
                        ignore_tls_errors: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        client_id: Set(Some(dc.id)),
                        external_id: Set(Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string())),
                        protocol: Set("torrent".to_string()),
                        release_title: Set("Trumped.Shared.2026".to_string()),
                        state: Set(DownloadState::ImportedSeeding.as_str().to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, crate::error::CoreError>(td.id)
                })
            })
            .await
            .unwrap();

        // Phase 1: first fatal tracker sighting sets fatal_tracker_error_since without reaping.
        let s1 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s1.seeding_completed, 0);
        let row1 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row1.state, DownloadState::ImportedSeeding.as_str());
        assert!(row1.fatal_tracker_error_since.is_some());

        // Phase 2: tracker recovers -> fatal_tracker_error_since cleared immediately.
        dead_phase.store(2, std::sync::atomic::Ordering::SeqCst);
        let s2 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s2.seeding_completed, 0);
        let row2 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row2.fatal_tracker_error_since, None);

        // Phase 3: fatal tracker persists past 30m grace -> reaped to Imported while preserving
        // local payload files on disk because cross-seed sibling BBBB shares payload_dir.
        dead_phase.store(3, std::sync::atomic::Ordering::SeqCst);
        let old_since = (Utc::now() - chrono::Duration::minutes(35)).fixed_offset();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    tracked_downloads::Entity::update_many()
                        .col_expr(
                            tracked_downloads::Column::FatalTrackerErrorSince,
                            sea_orm::sea_query::Expr::value(Some(old_since)),
                        )
                        .filter(tracked_downloads::Column::Id.eq(td_id))
                        .exec(tx)
                        .await?;
                    Ok::<_, crate::error::CoreError>(())
                })
            })
            .await
            .unwrap();
        let s3 = rt
            .acquisition
            .process_completed_downloads(CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(s3.seeding_completed, 1);
        let row3 = tracked_downloads::Entity::find_by_id(td_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row3.state, DownloadState::Imported.as_str());
        assert_eq!(row3.fatal_tracker_error_since, None);
        assert!(
            row3.status_message
                .as_deref()
                .is_some_and(|m| m.starts_with("Removed: unregistered/trumped on tracker")),
            "unexpected status_message: {:?}",
            row3.status_message
        );
        assert!(
            payload_file.exists(),
            "rTorrent cross-seed sibling must preserve local files on disk!"
        );
    }
}
