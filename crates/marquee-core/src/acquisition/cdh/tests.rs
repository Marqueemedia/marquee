//! Unit and regression tests for `acquisition::cdh` shared helpers.
//!
//! Covers category/label matching, path confinement, seed-limit checks, `load_tracked_episodes_map`
//! chunking, unpack markers, title normalization, relocation templates/timeouts, and blackhole clients.

use super::*;

#[test]
fn category_matches_checks_all_transmission_labels() {
    let labels = vec![
        "4k".to_string(),
        "marquee-movies".to_string(),
        "private".to_string(),
    ];
    assert!(category_matches(
        Some("marquee-movies"),
        Some("4k"),
        &labels
    ));
    assert!(category_matches(
        Some("MARQUEE-MOVIES"),
        Some("4k"),
        &labels
    ));
    assert!(!category_matches(Some("marquee-tv"), Some("4k"), &labels));
    assert!(category_matches(
        Some("marquee-tv"),
        Some("marquee-tv"),
        &[]
    ));
    assert!(!category_matches(
        Some("marquee-tv"),
        Some("marquee-movies"),
        &[]
    ));
}

#[test]
fn category_matches_checks_actual_category_even_when_labels_non_empty_and_normalizes_deluge() {
    let qbit_tags = vec!["4k-seed".to_string(), "private".to_string()];
    assert!(category_matches(
        Some("movies"),
        Some("movies"),
        &qbit_tags
    ));
    assert!(!category_matches(Some("tv"), Some("movies"), &qbit_tags));

    assert!(category_matches(
        Some("Marquee Movies!"),
        Some("marqueemovies"),
        &[]
    ));
    assert!(category_matches(
        Some("Marquee Movies!"),
        Some("other"),
        &["marqueemovies".to_string()]
    ));
    assert!(!category_matches(
        Some("Marquee TV"),
        Some("marqueemovies"),
        &[]
    ));
}

#[test]
fn path_is_within_enforces_directory_boundary() {
    assert!(path_is_within(
        "/array/downloads/Movie",
        "/array/downloads"
    ));
    assert!(path_is_within("/array/downloads", "/array/downloads/"));
    assert!(!path_is_within(
        "/array/downloads2/Movie",
        "/array/downloads"
    ));
}

fn sample_torrent_item(
    status: &str,
    progress_pct: f64,
    seed_ratio: Option<f64>,
    seed_time_secs: Option<i64>,
) -> QueueItem {
    QueueItem {
        client_id: "1".to_string(),
        client_name: "qBit".to_string(),
        client_type: DownloadClientType::Qbittorrent,
        protocol: DownloadProtocol::Torrent,
        external_id: "abc123".to_string(),
        title: "Movie.2025.2160p".to_string(),
        category: Some("movies".to_string()),
        labels: Vec::new(),
        status: status.to_string(),
        status_detail: None,
        size_bytes: 1_000_000,
        remaining_bytes: 0,
        progress_pct,
        download_speed_bps: 0,
        eta_seconds: None,
        seed_ratio,
        seed_time_secs,
        is_metadata_stalled: false,
        is_stalled: false,
        seeder_count: Some(5),
        remote_output_path: Some("/downloads/Movie.2025.2160p".to_string()),
        mapped_output_path: None,
        output_path_is_shared_root: false,
        fatal_tracker_error: None,
        is_actively_uploading: false,
        error_message: None,
    }
}

#[test]
fn paused_or_completed_100pct_torrent_must_satisfy_configured_seed_limits() {
    let cfg = AutomationSettings {
        default_seed_ratio_limit: Some(1.0),
        default_seed_time_limit_mins: Some(1440),
        ..Default::default()
    };

    let paused_under = sample_torrent_item("paused", 100.0, Some(0.2), Some(600));
    assert!(!is_seeding_finished(&paused_under, "", &[], &cfg, None));
    let completed_under = sample_torrent_item("completed", 100.0, Some(0.2), Some(600));
    assert!(!is_seeding_finished(&completed_under, "", &[], &cfg, None));

    let paused_ratio_met = sample_torrent_item("paused", 100.0, Some(1.0), Some(600));
    assert!(is_seeding_finished(&paused_ratio_met, "", &[], &cfg, None));

    let completed_time_met = sample_torrent_item("completed", 100.0, Some(0.2), Some(1440 * 60));
    assert!(is_seeding_finished(&completed_time_met, "", &[], &cfg, None));

    let no_limits = AutomationSettings::default();
    assert!(is_seeding_finished(&paused_under, "", &[], &no_limits, None));
    assert!(is_seeding_finished(
        &completed_under,
        "",
        &[],
        &no_limits,
        None
    ));
    let seeding_no_limits = sample_torrent_item("seeding", 100.0, Some(0.2), Some(600));
    assert!(!is_seeding_finished(
        &seeding_no_limits,
        "",
        &[],
        &no_limits,
        None
    ));
}

#[test]
fn paused_season_pack_respects_indexer_season_pack_seed_time_limit() {
    let cfg = AutomationSettings::default();
    let now = chrono::Utc::now().fixed_offset();
    let indexer = indexers::Model {
        id: 1,
        name: "PrivateTracker".to_string(),
        protocol: "torznab".to_string(),
        base_url: "https://tracker.example".to_string(),
        api_key_enc: None,
        categories_json: "[]".to_string(),
        enabled: true,
        enable_rss: true,
        enable_interactive_search: true,
        enable_automatic_search: true,
        priority: 25,
        rate_limit_per_min: 30,
        minimum_seeders: 1,
        use_proxy: false,
        download_client_id: None,
        api_path: "/api".to_string(),
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        total_queries: 0,
        total_failures: 0,
        consecutive_failures: 0,
        avg_response_ms: 0,
        last_error: None,
        backoff_until: None,
        last_checked_at: None,
        seed_ratio_limit: Some(2.0),
        seed_time_limit_mins: Some(1440),
        season_pack_seed_time_mins: Some(2880),
        freeleech_mode: "none".to_string(),
        skip_stalled_strikes: false,
        last_rss_guid: None,
        last_rss_pub_date: None,
        created_at: now,
        updated_at: now,
    };
    let season_eps = vec![EpisodeId::new(1), EpisodeId::new(2)];
    let under_pack = sample_torrent_item("completed", 100.0, Some(0.5), Some(1500 * 60));
    assert!(!is_seeding_finished(
        &under_pack,
        "Show.S01.1080p.WEB-DL",
        &season_eps,
        &cfg,
        Some(&indexer)
    ));
    let met_pack = sample_torrent_item("completed", 100.0, Some(0.5), Some(2880 * 60));
    assert!(is_seeding_finished(
        &met_pack,
        "Show.S01.1080p.WEB-DL",
        &season_eps,
        &cfg,
        Some(&indexer)
    ));
    // Multi-episode release (S01E01E02) uses regular seed_time_limit_mins, not season_pack_seed_time_mins.
    assert!(is_seeding_finished(
        &under_pack,
        "Show.S01E01E02.1080p.WEB-DL",
        &season_eps,
        &cfg,
        Some(&indexer)
    ));
}

#[tokio::test]
async fn load_tracked_episodes_map_chunks_over_500_ids() {
    use chrono::Utc;
    use marquee_db::entities::{
        episodes, media_items, seasons, tracked_download_episodes, tracked_downloads,
    };
    use sea_orm::{ActiveModelTrait, Set};

    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("chunk_test.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let (rows, ep_id) = db
        .write_tx(|tx| {
            Box::pin(async move {
                let media = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Chunk Show".to_string()),
                    sort_title: Set("chunk show".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(media.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep = episodes::ActiveModel {
                    media_item_id: Set(media.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Pilot".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let mut tds = Vec::with_capacity(550);
                for i in 0..550 {
                    let td = tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set(format!("Chunk.Show.S01E01.{i}")),
                        state: Set("queued".to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    if i == 0 || i == 549 {
                        tracked_download_episodes::ActiveModel {
                            tracked_download_id: Set(td.id),
                            episode_id: Set(ep.id),
                        }
                        .insert(tx)
                        .await?;
                    }
                    tds.push(td);
                }
                Ok::<_, CoreError>((tds, ep.id))
            })
        })
        .await
        .unwrap();

    let map = load_tracked_episodes_map(db.read().conn(), &rows)
        .await
        .unwrap();
    assert_eq!(map.get(&rows[0].id), Some(&vec![EpisodeId::new(ep_id)]));
    assert_eq!(map.get(&rows[549].id), Some(&vec![EpisodeId::new(ep_id)]));
    assert_eq!(map.len(), 2);
}

#[test]
fn unpack_marker_detection_is_case_insensitive_and_covers_tmp_and_ut() {
    for marker in [
        "_UNPACK_Movie.2025",
        "_unpack_show",
        "movie.part",
        "MOVIE.PART",
        "video.mkv.!qB",
        "video.mkv.!qb",
        "extracting.tmp",
        "EXTRACTING.TMP",
        "utorrent.mkv.!ut",
        "utorrent.mkv.!UT",
    ] {
        assert!(
            is_unpack_marker_name(marker),
            "expected '{marker}' to be recognized as an active unpack marker"
        );
    }
    for clean in ["Movie.2025.mkv", "Show.S01E01.mp4", "part1.mkv", "tmp_folder"] {
        assert!(
            !is_unpack_marker_name(clean),
            "expected '{clean}' NOT to be recognized as an unpack marker"
        );
    }
}

#[test]
fn normalize_match_title_aligns_ampersands_diacritics_and_extensions() {
    assert_eq!(
        normalize_match_title("Dungeons & Dragons: Honor Among Thieves.2023.nzb"),
        normalize_match_title("Dungeons.and.Dragons.Honor.Among.Thieves.2023")
    );
    assert_eq!(
        normalize_match_title("Amélie.2001.1080p.torrent"),
        normalize_match_title("Amelie.2001.1080p")
    );
}

#[test]
fn resolve_relocate_target_supports_optional_category_placeholder_and_windows_paths() {
    assert_eq!(
        resolve_relocate_target("/data/torrents/seeding", Some("movies")),
        "/data/torrents/seeding"
    );
    assert_eq!(
        resolve_relocate_target("/data/torrents/seeding/{category}", Some("movies")),
        "/data/torrents/seeding/movies"
    );
    assert_eq!(
        resolve_relocate_target("/data/torrents/seeding/{category}", Some("../evil/cat")),
        "/data/torrents/seeding/evilcat"
    );
    assert_eq!(
        resolve_relocate_target("/data/torrents/seeding/{category}", None),
        "/data/torrents/seeding"
    );
    assert_eq!(
        relocate_base_dir("/data/torrents/seeding/{category}"),
        "/data/torrents/seeding"
    );
    assert!(path_is_within(
        r"D:\Seeding\Movies\Matrix.mkv",
        r"d:\seeding\movies"
    ));
}

#[test]
fn relocation_timeout_scales_with_size_and_clamps_bounds() {
    let gib = 1024_u64 * 1024 * 1024;
    assert_eq!(relocation_timeout_minutes(0), 15);
    assert_eq!(relocation_timeout_minutes(500 * 1024 * 1024), 15);
    assert_eq!(relocation_timeout_minutes(60 * gib), 75);
    assert_eq!(relocation_timeout_minutes(250 * gib), 180);
    assert_eq!(relocation_moving_ceiling_minutes(0), 180);
    assert_eq!(relocation_moving_ceiling_minutes(100 * gib), 345);
}

#[test]
fn torrent_blackhole_is_seeding_finished_even_with_explicit_seed_limits() {
    let cfg = AutomationSettings {
        default_seed_ratio_limit: Some(2.0),
        default_seed_time_limit_mins: Some(1440),
        ..Default::default()
    };
    let mut bh = sample_torrent_item("completed", 100.0, None, None);
    bh.client_type = DownloadClientType::TorrentBlackhole;
    assert!(is_seeding_finished(&bh, "", &[], &cfg, None));
}

#[test]
fn resolve_relocate_target_for_tracked_prefers_matching_label_for_transmission() {
    let labels = vec!["4k".to_string(), "movies".to_string()];
    assert_eq!(
        resolve_relocate_target_for_tracked(
            "/data/seeding/{category}",
            Some("movies"),
            Some("4k"),
            &labels
        ),
        "/data/seeding/movies"
    );
    assert_eq!(resolve_relocate_target("/{category}", None), "");
}

#[test]
fn anime_batch_is_recognized_as_season_pack_for_seed_time() {
    let cfg = AutomationSettings::default();
    let now = chrono::Utc::now().fixed_offset();
    let indexer = indexers::Model {
        id: 1,
        name: "AnimeTracker".to_string(),
        protocol: "torznab".to_string(),
        base_url: "https://anime.example".to_string(),
        api_key_enc: None,
        categories_json: "[]".to_string(),
        enabled: true,
        enable_rss: true,
        enable_interactive_search: true,
        enable_automatic_search: true,
        priority: 25,
        rate_limit_per_min: 30,
        minimum_seeders: 1,
        use_proxy: false,
        download_client_id: None,
        api_path: "/api".to_string(),
        additional_params: None,
        retention_days: None,
        allow_insecure_tls: false,
        total_queries: 0,
        total_failures: 0,
        consecutive_failures: 0,
        avg_response_ms: 0,
        last_error: None,
        backoff_until: None,
        last_checked_at: None,
        seed_ratio_limit: Some(2.0),
        seed_time_limit_mins: Some(1440),
        season_pack_seed_time_mins: Some(2880),
        freeleech_mode: "none".to_string(),
        skip_stalled_strikes: false,
        last_rss_guid: None,
        last_rss_pub_date: None,
        created_at: now,
        updated_at: now,
    };
    let eps = vec![EpisodeId::new(1), EpisodeId::new(2), EpisodeId::new(3)];
    let under_pack = sample_torrent_item("completed", 100.0, Some(0.5), Some(1500 * 60));
    assert!(!is_seeding_finished(
        &under_pack,
        "[SubsPlease] Frieren S02 - 01-12 [Batch] [1080p]",
        &eps,
        &cfg,
        Some(&indexer)
    ));
}

#[tokio::test]
async fn suppressed_fourth_fallback_does_not_mark_fallback_triggered() {
    use chrono::Utc;
    use marquee_db::entities::{libraries, media_items, root_folders, tracked_downloads, version_targets};
    use marquee_domain::DownloadState;
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let dir = tempfile::TempDir::new().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("fallback_cap.db").display()
    );
    let db = crate::connect_migrate_and_bootstrap(&db_url).await.unwrap();
    let key = std::sync::Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let rt = crate::runtime::AppRuntime::new(db.clone(), key);
    let now = Utc::now().fixed_offset();

    let fourth = db
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".into()),
                    media_type: Set("movie".into()),
                    default_monitor_preset: Set("all".into()),
                    default_minimum_availability: Set("released".into()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/movies".into()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let media = media_items::ActiveModel {
                    media_type: Set("movie".into()),
                    title: Set("Cap Test".into()),
                    sort_title: Set("cap test".into()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(media.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".into()),
                    folder_path: Set("Cap Test".into()),
                    monitored: Set(true),
                    monitor_preset: Set("all".into()),
                    monitor_new_items: Set("all".into()),
                    minimum_availability: Set("released".into()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".into()),
                    routing_mode: Set("auto".into()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for i in 0..3 {
                    tracked_downloads::ActiveModel {
                        media_item_id: Set(Some(media.id)),
                        version_target_id: Set(Some(vt.id)),
                        protocol: Set("torrent".into()),
                        release_title: Set(format!("Prior.Fail.{i}")),
                        state: Set(DownloadState::Failed.as_str().to_string()),
                        fallback_triggered: Set(true),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                let fourth = tracked_downloads::ActiveModel {
                    media_item_id: Set(Some(media.id)),
                    version_target_id: Set(Some(vt.id)),
                    protocol: Set("torrent".into()),
                    release_title: Set("Fourth.Fail".into()),
                    state: Set(DownloadState::Failed.as_str().to_string()),
                    fallback_triggered: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(fourth)
            })
        })
        .await
        .unwrap();

    let mut summary = CdhCycleSummary::default();
    let triggered = rt
        .acquisition
        .queue_fallback_search_if_eligible(&fourth, &[], &mut summary)
        .await;
    assert!(!triggered);
    let fourth_row = tracked_downloads::Entity::find_by_id(fourth.id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !fourth_row.fallback_triggered,
        "suppressed fallback must leave fallback_triggered=false"
    );
}
