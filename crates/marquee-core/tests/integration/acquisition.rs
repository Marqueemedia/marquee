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

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe("phase_3c_test.sqlite", true).await
}

async fn setup_movie_target(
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
                QualityTierConfig {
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

    (lib, movie, prof, target)
}

async fn mount_qbit_auth_and_version(srv: &MockServer, version: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string(version))
        .mount(srv)
        .await;
}

#[tokio::test]
async fn download_clients_indexers_mappings_and_blocklist_crud_and_secret_encryption() {
    let (_dir, rt) = test_runtime().await;
    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;

    let idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "secret-idx-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="TestTorznab" />
  <searching>
    <search available="yes" />
    <movie-search available="yes" />
    <tv-search available="yes" />
  </searching>
  <categories>
    <category id="2000" name="Movies" />
  </categories>
</caps>"#,
        ))
        .mount(&idx_srv)
        .await;

    // 1. Download client CRUD + SSRF reject + secret encryption
    let bad_ssrf = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "SSRF".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://169.254.169.254/".to_string(),
            username: None,
            secret: Some("pass".to_string()),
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
        .await;
    assert!(matches!(bad_ssrf, Err(CoreError::Validation { .. })));

    let client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "qBit Main".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("qbit-bearer-token".to_string()),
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
    assert!(client.has_secret);
    assert_eq!(client.protocol, DownloadProtocol::Torrent);

    // Verify encrypted at rest in DB
    let raw_dc = download_clients::Entity::find_by_id(client.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let enc_secret = raw_dc.secret_enc.unwrap();
    assert!(enc_secret.starts_with("v2:"));
    assert!(!enc_secret.contains("qbit-bearer-token"));

    // Preserve existing secret when updating with secret: None
    let updated_dc = rt
        .acquisition
        .update_download_client(
            client.id,
            SaveDownloadClientInput {
                name: "qBit Main".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: qbit_srv.uri(),
                username: None,
                secret: None,
                category_movies: Some("radarr".to_string()),
                category_tv: None,
                category_anime: None,
                priority: 2,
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
    assert!(updated_dc.has_secret);
    assert_eq!(updated_dc.category_movies, "radarr");

    let dc_test = rt.acquisition.test_download_client(client.id).await.unwrap();
    assert!(dc_test.ok);
    assert_eq!(dc_test.version.as_deref(), Some("v5.0.3"));

    // 2. Remote Path Mapping CRUD
    let rpm = rt
        .acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: "/downloads/complete".to_string(),
            local_path: "/mnt/downloads".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        rt.acquisition.list_remote_path_mappings().await.unwrap().len(),
        1
    );
    rt.acquisition.delete_remote_path_mapping(rpm.id).await.unwrap();

    // 3. Indexer CRUD + encrypted api_key + test_indexer
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Main Torznab".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some("secret-idx-key".to_string()),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: Some(client.id),
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: Some(1.5),
            seed_time_limit_mins: Some(1440),
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(idx.has_api_key);
    let raw_idx = indexers::Entity::find_by_id(idx.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_idx.api_key_enc.as_deref().unwrap().starts_with("v2:"));

    let caps = rt.acquisition.test_indexer(idx.id).await.unwrap();
    assert_eq!(caps.server_title.as_deref(), Some("TestTorznab"));

    // 4. Blocklist CRUD
    let bl = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            indexer_name: Some("Main Torznab".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Bad.Release.2024.1080p-FAKE".to_string(),
            download_id: Some("badhash123".to_string()),
            reason: "Malware detected".to_string(),
        })
        .await
        .unwrap();
    assert!(
        rt.acquisition
            .is_release_blocklisted("Bad.Release.2024.1080p-FAKE", None)
            .await
            .unwrap()
    );
    rt.acquisition.delete_blocklist_entry(bl.id).await.unwrap();
    assert!(
        !rt.acquisition
            .is_release_blocklisted("Bad.Release.2024.1080p-FAKE", None)
            .await
            .unwrap()
    );
}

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
            required: vec![],
            ignored: vec!["CAMRip".to_string(), "/YIFY$/i".to_string()],
            indexer_id: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Disable default delay profile so RSS sync grabs immediately
    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.into_iter().find(|d| d.is_default).unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: false,
                is_default: true,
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
            api_key: Some("k".to_string()),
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
async fn acquisition_origin_change_guard_and_url_redaction() {
    let (_dir, rt) = test_runtime().await;

    // 1. Fail-closed origin-change check on download_clients and indexers
    let dc_a = MockServer::start().await;
    let dc_b = MockServer::start().await;
    let saved_dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "qBit Guard".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dc_a.uri(),
            username: Some("admin".to_string()),
            secret: Some("topsecret".to_string()),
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

    // Changing origin without re-supplying secret must fail closed
    let origin_err = rt
        .acquisition
        .update_download_client(
            saved_dc.id,
            SaveDownloadClientInput {
                name: "qBit Guard".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: dc_b.uri(),
                username: Some("admin".to_string()),
                secret: None,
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
            },
        )
        .await;
    assert!(matches!(origin_err, Err(CoreError::Validation { .. })));

    // Same for indexer origin change without re-supplying api_key
    let idx_a = MockServer::start().await;
    let idx_b = MockServer::start().await;
    let saved_idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Torznab Guard".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_a.uri(),
            api_key: Some("idx-key-123".to_string()),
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
            additional_params: Some("token=secret999&cat=2000".to_string()),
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
    assert!(
        saved_idx
            .additional_params
            .as_deref()
            .is_some_and(|p| p.contains("token=REDACTED") && !p.contains("secret999"))
    );

    let idx_origin_err = rt
        .acquisition
        .update_indexer(
            saved_idx.id,
            SaveIndexerInput {
                name: "Torznab Guard".to_string(),
                protocol: IndexerProtocol::Torznab,
                base_url: idx_b.uri(),
                api_key: None,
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
            },
        )
        .await;
    assert!(matches!(idx_origin_err, Err(CoreError::Validation { .. })));
    rt.acquisition
        .delete_download_client(saved_dc.id)
        .await
        .unwrap();
    rt.acquisition.delete_indexer(saved_idx.id).await.unwrap();

    // 2. redact_urls_in_text strips embedded creds in prose & EvaluatedReleaseView omits download_url
    let redacted_err = marquee_integrations::http::redact_urls_in_text(
        "Request failed on https://alice:hunter2@tracker.test/dl?apikey=XYZ123&passkey=PASS due to timeout",
    );
    assert!(!redacted_err.contains("hunter2"));
    assert!(!redacted_err.contains("XYZ123"));
    assert!(!redacted_err.contains("PASS"));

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
    assert!(matches!(ro_res, Err(CoreError::Validation { .. })));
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
                    name: "Bluray-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    name: "Bluray-720p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: None,
                },
                QualityTierConfig {
                    name: "Bluray-480p".to_string(),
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

    let tv_root = dir.path().join("tv_root");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Library".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof.id),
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
            api_key: Some("TOP_SECRET".to_string()),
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
            api_key: Some("key-a".into()),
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
            api_key: Some("key-b".into()),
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
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![anime_tag.id],
            inherit_library_defaults: false,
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
            api_key: Some("k".into()),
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
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
async fn stored_secret_origin_guards_block_exfiltration_across_test_and_prowlarr_endpoints() {
    let (_dir, rt) = test_runtime().await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "qBit Secret".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:18080".to_string(),
            username: Some("admin".to_string()),
            secret: Some("super-secret-dc".to_string()),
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

    // Testing a saved download client against a different origin without re-entering secret must fail.
    let err_dc = rt
        .acquisition
        .test_download_client_config(
            Some(dc.id),
            DownloadClientType::Qbittorrent,
            "http://127.0.0.1:19999",
            Some("admin".to_string()),
            None,
            false,
        )
        .await;
    assert!(matches!(err_dc, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "secret"));

    // Create indexer with non-finite seed_ratio_limit (must normalize to None) and secret API key.
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Idx Secret".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: Some("super-secret-idx".to_string()),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 30,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: Some(f64::INFINITY),
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert_eq!(idx.seed_ratio_limit, None);

    // Testing a saved indexer against a different origin without re-entering api_key must fail.
    let err_idx = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Torznab,
            "http://127.0.0.1:19998",
            Some("/api".to_string()),
            None,
            false,
            None,
            None,
        )
        .await;
    assert!(matches!(err_idx, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    // Prowlarr origin guards on save, test, and sync.
    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: "http://127.0.0.1:19696".to_string(),
            api_key: Some("prowlarr-secret".to_string()),
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: String::new(),
        })
        .await
        .unwrap();

    let err_save = rt
        .acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: "http://127.0.0.1:29696".to_string(),
            api_key: None,
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: String::new(),
        })
        .await;
    assert!(matches!(err_save, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    let err_test = rt
        .acquisition
        .test_prowlarr_connection(Some("http://127.0.0.1:29696"), None)
        .await;
    assert!(matches!(err_test, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    let err_sync = rt
        .acquisition
        .sync_prowlarr(Some("http://127.0.0.1:29696"), None, None, None)
        .await;
    assert!(matches!(err_sync, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    // Blank blocklist lookup must return false without querying empty title.
    assert!(
        !rt.acquisition
            .is_release_blocklisted("   ", None)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn prowlarr_sync_honors_tag_filter_and_preserves_local_overrides() {
    let (_dir, rt) = test_runtime().await;
    let prowlarr_srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Prowlarr",
            "version": "1.25.0"
        })))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "label": "marquee" },
            { "id": 2, "label": "other" }
        ])))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 10,
                "name": "Tagged Indexer",
                "enable": true,
                "protocol": "torrent",
                "priority": 15,
                "tags": [1],
                "fields": [{ "name": "minimumSeeders", "value": 2 }],
                "capabilities": { "categories": [{ "id": 2000 }] }
            },
            {
                "id": 11,
                "name": "Untagged Indexer",
                "enable": true,
                "protocol": "torrent",
                "priority": 25,
                "tags": [2],
                "fields": [],
                "capabilities": { "categories": [{ "id": 2000 }] }
            }
        ])))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "Tagged qBit",
                "enable": true,
                "implementation": "QBittorrent",
                "priority": 1,
                "tags": [1],
                "fields": [
                    { "name": "host", "value": "127.0.0.1" },
                    { "name": "port", "value": 8080 },
                    { "name": "useSsl", "value": false },
                    { "name": "username", "value": "admin" },
                    { "name": "password", "value": "secret-pass" }
                ]
            },
            {
                "name": "Other qBit",
                "enable": true,
                "implementation": "QBittorrent",
                "priority": 2,
                "tags": [2],
                "fields": [
                    { "name": "host", "value": "127.0.0.1" },
                    { "name": "port", "value": 8081 },
                    { "name": "useSsl", "value": false }
                ]
            }
        ])))
        .mount(&prowlarr_srv)
        .await;

    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: prowlarr_srv.uri(),
            api_key: Some("prowlarr-key-123".to_string()),
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: "Marquee".to_string(),
        })
        .await
        .unwrap();

    // First sync creates only the items matching tag_filter = "Marquee".
    let s1 = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert_eq!(s1.indexers_created, 1);
    assert_eq!(s1.download_clients_created, 1);

    let idxs = rt.acquisition.list_indexers().await.unwrap();
    assert_eq!(idxs.len(), 1);
    assert_eq!(idxs[0].name, "Tagged Indexer");
    let dcs = rt.acquisition.list_download_clients().await.unwrap();
    assert_eq!(dcs.len(), 1);
    assert_eq!(dcs[0].name, "Tagged qBit");

    // Customize local settings on both the synced indexer and synced download client.
    rt.acquisition
        .update_indexer(
            idxs[0].id,
            SaveIndexerInput {
                name: idxs[0].name.clone(),
                protocol: idxs[0].protocol,
                base_url: idxs[0].base_url.clone(),
                api_key: None,
                categories: idxs[0].categories.clone(),
                enabled: true,
                enable_rss: false,
                enable_interactive_search: true,
                enable_automatic_search: false,
                priority: idxs[0].priority,
                rate_limit_per_min: 12,
                minimum_seeders: idxs[0].minimum_seeders,
                use_proxy: false,
                download_client_id: None,
                api_path: Some(idxs[0].api_path.clone()),
                additional_params: Some("passkey=rawsecret123".to_string()),
                retention_days: Some(365),
                allow_insecure_tls: true,
                seed_ratio_limit: Some(2.0),
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::Prefer,
                skip_stalled_strikes: true,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    rt.acquisition
        .update_download_client(
            dcs[0].id,
            SaveDownloadClientInput {
                name: dcs[0].name.clone(),
                client_type: dcs[0].client_type,
                base_url: dcs[0].base_url.clone(),
                username: dcs[0].username.clone(),
                secret: None,
                category_movies: Some(dcs[0].category_movies.clone()),
                category_tv: Some(dcs[0].category_tv.clone()),
                category_anime: Some(dcs[0].category_anime.clone()),
                priority: dcs[0].priority,
                enabled: true,
                remove_completed: false,
                remove_failed: false,
                add_paused: false,
                ignore_tls_errors: true,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // Second sync must update both while preserving local settings and unredacted additional_params.
    let s2 = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert_eq!(s2.indexers_updated, 1);
    assert_eq!(s2.download_clients_updated, 1);

    let idx_after = rt.acquisition.get_indexer(idxs[0].id).await.unwrap();
    assert!(!idx_after.enable_rss);
    assert!(!idx_after.enable_automatic_search);
    assert_eq!(idx_after.rate_limit_per_min, 12);
    assert_eq!(idx_after.retention_days, Some(365));
    assert!(idx_after.allow_insecure_tls);
    assert_eq!(idx_after.additional_params.as_deref(), Some("passkey=REDACTED"));
    let raw_idx = indexers::Entity::find_by_id(idxs[0].id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let enc_params = raw_idx
        .additional_params
        .as_deref()
        .expect("encrypted additional_params");
    assert!(enc_params.starts_with("enc:"));
    assert!(!enc_params.contains("rawsecret123"));
    let decrypted = rt
        .secret_key
        .decrypt_with_aad(
            enc_params.strip_prefix("enc:").unwrap(),
            format!("indexers:additional_params:{}", raw_idx.id).as_bytes(),
        )
        .expect("decrypt preserved additional_params");
    assert_eq!(
        secrecy::ExposeSecret::expose_secret(&decrypted),
        "passkey=rawsecret123"
    );

    let dc_after = rt.acquisition.get_download_client(dcs[0].id).await.unwrap();
    assert!(!dc_after.remove_completed);
    assert!(!dc_after.remove_failed);
    assert!(dc_after.ignore_tls_errors);
}

#[tokio::test]
async fn delayed_grab_validates_inputs_and_avoids_destructive_partial_supersede() {
    let (dir, rt) = test_runtime().await;
    let tv_root = dir.path().join("tv");
    std::fs::create_dir_all(&tv_root).unwrap();

    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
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
                QualityTierConfig {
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
async fn delete_download_client_blocks_active_and_allows_terminal_tracked_downloads() {
    let (_dir, rt) = test_runtime().await;
    let client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "Removable qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:8080".to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 10,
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

    let now = Utc::now().fixed_offset();
    let td_id = rt
        .db
        .write_tx(|tx| {
            let cid = client.id.as_i64();
            Box::pin(async move {
                let row = tracked_downloads::ActiveModel {
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("active-hash-1".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Active.Movie.2025.1080p.mkv".to_string()),
                    state: Set(DownloadState::Downloading.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(row.id)
            })
        })
        .await
        .unwrap();

    // Active download must block deletion with 409 Conflict.
    let err = rt
        .acquisition
        .delete_download_client(client.id)
        .await
        .expect_err("active download must block client deletion");
    assert!(matches!(err, CoreError::Conflict(_)));

    // Once terminal ('imported'), deleting the client must succeed and set client_id = NULL.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = tracked_downloads::Entity::find_by_id(td_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut act: tracked_downloads::ActiveModel = row.into();
                act.state = Set(DownloadState::Imported.as_str().to_string());
                act.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .delete_download_client(client.id)
        .await
        .expect("client with only terminal tracked downloads must be deletable");

    let preserved = tracked_downloads::Entity::find_by_id(td_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("terminal tracked download row must remain preserved");
    assert_eq!(preserved.client_id, None);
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
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
async fn wave2a_read_only_safe_mode_blocks_grabs_blackhole_probes_and_short_circuits_loops() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    let bh_dir = dir.path().join("blackhole_watch");
    std::fs::create_dir_all(&bh_dir).unwrap();
    let bh_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "Blackhole Safe Test".to_string(),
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

    // Enable Read-Only Safe Mode.
    let mm_cfg = MediaManagementConfig {
        read_only_mode: true,
        ..Default::default()
    };
    rt.config_store
        .set_json(marquee_core::CONFIG_KEY_MEDIA_MANAGEMENT, &mm_cfg, 1)
        .await
        .unwrap();

    // 1. Direct grab and delayed hold both fail with Forbidden.
    let req = GrabReleaseRequest {
        version_target_id: target.summary.id,
        episode_ids: vec![],
        release_title: "Inception.2010.1080p.BluRay.x264-GRP".to_string(),
        download_url: "magnet:?xt=urn:btih:1234567890abcdef1234567890abcdef12345678".to_string(),
        protocol: DownloadProtocol::Torrent,
        indexer_id: None,
        indexer_name: None,
        download_client_id: Some(bh_client.id),
        quality: Some("Bluray-1080p".to_string()),
        custom_format_score: Some(0),
        size_bytes: None,
        published_at: Some(Utc::now()),
        info_hash: None,
        is_season_pack: false,
        bypass_delay: true,
        fallback_triggered: false,
    };
    assert!(matches!(
        rt.acquisition.grab_release(req.clone()).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.acquisition.hold_or_grab_release(req).await,
        Err(CoreError::Forbidden(_))
    ));

    // 2. Blackhole probe tests are blocked with Forbidden (no probe files written).
    assert!(matches!(
        rt.acquisition.test_download_client(bh_client.id).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.acquisition
            .test_download_client_config(
                None,
                DownloadClientType::TorrentBlackhole,
                &bh_dir.to_string_lossy(),
                None,
                None,
                false,
            )
            .await,
        Err(CoreError::Forbidden(_))
    ));

    // 3. RSS sync, sweep, and delayed grab processor short-circuit cleanly with empty summaries.
    let rss = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rss.indexers_polled, 0);
    assert_eq!(rss.grabs_triggered, 0);

    let sweep = rt
        .acquisition
        .missing_upgrade_sweep(10, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sweep.targets_checked, 0);
    assert_eq!(sweep.searches_run, 0);

    let delayed = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert_eq!(delayed.checked, 0);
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
            api_key: Some("k".to_string()),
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
            name: "TV 1080p Overlap".to_string(),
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
    let tv_root = dir.path().join("tv_overlap_root");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Overlap".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(tv_prof.id),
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
            api_key: Some("k".to_string()),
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
            api_key: Some("k".to_string()),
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
            api_key: Some("k".to_string()),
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
                language: "english_only".to_string(),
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
            edition: None,
            preferred_language: Some("fr".to_string()), // normalizes to "French"
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
            edition: Some("Director's Cut".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
            api_key: Some("k".to_string()),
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

