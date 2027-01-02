//! Unit tests for version target CRUD, duplicate conflicts, outbox emission, and bulk chunking.
//!
//! Exercises `TargetService` against an isolated SQLite DB and temp media roots.
//! Does *not* own relocation disk tests (`targets::relocation::cleanup`).
//! Invariant: verifies unique label conflict errors and deduplicated `MediaUpdated` events.

use super::*;
use crate::targets::*;
use marquee_db::entities::outbox_events;
use marquee_domain::{MediaType, MinimumAvailability, MonitorPreset, SourceKind};
use tempfile::TempDir;

use crate::catalog::UpsertMovieInput;
use crate::crypto::SecretKey;
use crate::libraries::CreateLibraryInput;
use crate::media_fs::{OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, OUTBOX_TOPIC_NOTIFICATION_DISPATCH};
use crate::runtime::AppRuntime;
use crate::targets::{BulkUpdateTargetsInput, UpsertMediaFileInput};

async fn setup_runtime() -> (TempDir, Arc<AppRuntime>) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("targets_unit.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let rt = Arc::new(AppRuntime::new(pools, key));
    (dir, rt)
}

#[tokio::test]
async fn duplicate_target_label_conflicts_and_deletes_emit_outbox_events() {
    let (dir, rt) = setup_runtime().await;
    let movies_dir = dir.path().join("movies");
    std::fs::create_dir_all(&movies_dir).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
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
            is_default: false,
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    let item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Blade Runner".to_string(),
            year: Some(1982),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(117),
            content_rating: None,
            original_language: Some("en".to_string()),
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

    let t1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Blade Runner (1982)".to_string(),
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

    // Duplicate (library_id, media_item_id, label) must return CoreError::Conflict.
    let dup = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Blade Runner (1982) Alt".to_string(),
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
        .await;
    assert!(matches!(dup, Err(CoreError::Conflict(_))));

    // Attach a file and delete it -> must emit delete refresh + delete notification.
    let mf = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: t1.summary.id,
            relative_path: "Blade Runner (1982).mkv".to_string(),
            size_bytes: 1_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();
    rt.targets.remove_media_file(mf.id).await.unwrap();

    let events_after_file_del = outbox_events::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(events_after_file_del.iter().any(|e| {
        e.topic == OUTBOX_TOPIC_MEDIA_SERVER_REFRESH && e.payload_json.contains("\"delete\"")
    }));
    assert!(events_after_file_del.iter().any(|e| {
        e.topic == OUTBOX_TOPIC_NOTIFICATION_DISPATCH && e.payload_json.contains("\"delete\"")
    }));

    // Deleting target also emits delete refresh + delete notification.
    rt.targets
        .delete_target(t1.summary.id, false, false)
        .await
        .unwrap();
    let events_after_target_del = outbox_events::Entity::find()
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(
        events_after_target_del
            .iter()
            .filter(|e| e.topic == OUTBOX_TOPIC_NOTIFICATION_DISPATCH)
            .count()
            >= 2
    );
}

#[tokio::test]
async fn bulk_update_targets_chunks_rollups_across_multiple_batches() {
    let (dir, rt) = setup_runtime().await;
    let movies_dir = dir.path().join("bulk_movies");
    std::fs::create_dir_all(&movies_dir).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bulk Movies".to_string(),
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
            is_default: false,
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    // Create 25 targets (> BULK_ROLLUP_CHUNK_SIZE = 20) to exercise multi-chunk rollups.
    let mut target_ids = Vec::new();
    for i in 0..25 {
        let item = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: format!("Bulk Film {i}"),
                year: Some(2000 + i),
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
        let t = rt
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib.id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: format!("Bulk Film {i}"),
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
        target_ids.push(t.summary.id);
    }

    let updated = rt
        .targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids,
            monitored: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(updated.len(), 25);
    assert!(updated.iter().all(|t| !t.monitored));
}

#[tokio::test]
async fn bulk_update_targets_batches_tags_and_deduplicates_media_events() {
    let (dir, rt) = setup_runtime().await;
    let movies_dir = dir.path().join("bulk_tags");
    std::fs::create_dir_all(&movies_dir).unwrap();

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bulk Tags".to_string(),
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
            is_default: false,
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;
    let tag_a = rt.tags.create("4k").await.unwrap();
    let tag_b = rt.tags.create("hdr").await.unwrap();

    let item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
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

    let t1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "1080p".to_string(),
            folder_path: "Dune (2021) 1080p".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_a.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let t2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "4K".to_string(),
            folder_path: "Dune (2021) 4K".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_a.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let mut rx = rt.events.subscribe();
    let updated = rt
        .targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids: vec![t1.summary.id, t2.summary.id],
            add_tag_ids: vec![tag_b.id],
            remove_tag_ids: vec![tag_a.id],
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(updated.len(), 2);
    for summary in &updated {
        assert_eq!(summary.tag_ids, vec![tag_b.id]);
    }

    // Only one deduplicated MediaUpdated event should be published for the shared media_item_id.
    let mut media_events = 0usize;
    while let Ok(ev) = rx.try_recv() {
        if matches!(
            ev,
            DomainEvent::MediaUpdated { media_item_id, ref reason }
                if media_item_id == item.id && reason == "target.bulk_updated"
        ) {
            media_events += 1;
        }
    }
    assert_eq!(media_events, 1);
}

#[tokio::test]
async fn create_target_backfills_unassigned_collection_and_rejects_duplicate_target_or_folder() {
    let (dir, rt) = setup_runtime().await;
    let movies_dir = dir.path().join("movies-backfill");
    std::fs::create_dir_all(&movies_dir).unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Backfill".to_string(),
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
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;
    let col = rt
        .catalog
        .upsert_collection(crate::catalog::UpsertCollectionInput {
            tmdb_id: 9001,
            title: "Dune Collection".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![],
        })
        .await
        .unwrap();
    assert_eq!(col.summary.library_id, None);

    let item_a = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
            content_rating: None,
            original_language: None,
            collection_id: Some(col.summary.id),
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
    let item_b = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune Two".to_string(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(166),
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

    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_a.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Dune (2021)".to_string(),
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

    // Collection created without library defaults is backfilled from its first movie target.
    let col_after = rt.catalog.get_collection(col.summary.id).await.unwrap();
    assert_eq!(col_after.summary.library_id, Some(lib.id));
    assert_eq!(col_after.summary.root_folder_id, Some(rf_id));

    // Same movie, same folder & targeting under a different label -> 409 Conflict.
    let dup_same = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_a.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "OtherLabel".to_string(),
            folder_path: "Dune (2021)".to_string(),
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
        .await;
    assert!(matches!(dup_same, Err(CoreError::Conflict(_))));

    // Different movie claiming the same folder_path in the same root folder -> 409 Conflict.
    let dup_other = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_b.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "dune (2021)".to_string(),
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
        .await;
    assert!(matches!(dup_other, Err(CoreError::Conflict(_))));
}

#[tokio::test]
async fn default_daily_quality_profile_validates_and_auto_routes_daily_series() {
    use crate::catalog::UpsertSeriesInput;
    use crate::libraries::UpdateLibraryInput;
    use marquee_domain::{EpisodeOrdering, SeriesType};

    let (dir, rt) = setup_runtime().await;
    let tv_dir = dir.path().join("tv");
    let movie_dir = dir.path().join("movies");
    std::fs::create_dir_all(&tv_dir).unwrap();
    std::fs::create_dir_all(&movie_dir).unwrap();

    let profiles = rt.quality.list_profiles().await.unwrap();
    let weekly_pid = profiles
        .iter()
        .find(|p| p.name == "TV — Weekly 1080p")
        .unwrap()
        .id;
    let daily_pid = profiles
        .iter()
        .find(|p| p.name == "TV — Daily & Broadcast")
        .unwrap()
        .id;
    let movie_pid = profiles
        .iter()
        .find(|p| p.name == "Movies — 1080p")
        .unwrap()
        .id;

    // 1. Non-existent profile ID -> Validation error.
    let bad_missing = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bad Missing Daily".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(weekly_pid),
            default_daily_quality_profile_id: Some(QualityProfileId::new(999_999_999)),
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await;
    assert!(
        matches!(bad_missing, Err(CoreError::Validation { .. }) | Err(CoreError::NotFound(_))),
        "expected validation/not-found for missing profile, got {bad_missing:?}"
    );

    // 2. Movie profile on a Series library -> Validation error.
    let bad_compat = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bad Movie On TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(weekly_pid),
            default_daily_quality_profile_id: Some(movie_pid),
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await;
    assert!(
        matches!(bad_compat, Err(CoreError::Validation { .. })),
        "expected validation for movie profile on series library, got {bad_compat:?}"
    );

    // 3. Setting default_daily_quality_profile_id on a Movie library -> Validation error.
    let bad_lib_type = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bad Daily On Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(movie_pid),
            default_daily_quality_profile_id: Some(daily_pid),
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movie_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await;
    assert!(
        matches!(bad_lib_type, Err(CoreError::Validation { .. })),
        "expected validation for daily profile on movie library, got {bad_lib_type:?}"
    );

    // 4. Valid Series library routes Daily -> daily_pid and Weekly -> weekly_pid,
    // blocks narrowing daily_pid away from series/any, and allows PATCH clearing to None.
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Shows".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(weekly_pid),
            default_daily_quality_profile_id: Some(daily_pid),
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec![tv_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    let daily_show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "The Daily Show".to_string(),
            year: Some(1996),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Daily,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let weekly_show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: None,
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
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let t_daily = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: daily_show.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "The Daily Show (1996)".to_string(),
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
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let t_weekly = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: weekly_show.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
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
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    assert_eq!(t_daily.summary.quality_profile_id, Some(daily_pid));
    assert_eq!(t_weekly.summary.quality_profile_id, Some(weekly_pid));

    // Narrowing daily_pid away from 'series' while referenced by lib.default_daily_quality_profile_id must 409.
    let daily_view = rt.quality.get_profile(daily_pid).await.unwrap();
    let narrow_res = rt
        .quality
        .update_profile(
            daily_pid,
            crate::quality::SaveQualityProfileInput {
                default_label: None,
                name: daily_view.name,
                media_type: marquee_domain::VirtualMediaType::Movie,
                language: daily_view.language,
                mode: daily_view.mode,
                upgrade_allowed: daily_view.upgrade_allowed,
                cutoff_quality: daily_view.cutoff_quality,
                min_format_score: daily_view.min_format_score,
                cutoff_format_score: daily_view.cutoff_format_score,
                min_upgrade_increment: daily_view.min_upgrade_increment,
                qualities: daily_view.qualities,
                format_scores: daily_view.format_scores,
                simple_config: daily_view.simple_config,
            },
        )
        .await;
    assert!(
        matches!(narrow_res, Err(CoreError::Conflict(_))),
        "expected Conflict narrowing referenced daily profile, got {narrow_res:?}"
    );

    // Clearing default_daily_quality_profile_id via PATCH works cleanly.
    let cleared = rt
        .libraries
        .update(
            lib.id,
            UpdateLibraryInput {
                default_daily_quality_profile_id: Some(None),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cleared.default_daily_quality_profile_id, None);
}

#[tokio::test]
async fn pg_concurrent_daily_profile_update_and_delete_lock_ordering() {
    use crate::libraries::UpdateLibraryInput;

    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };

    let db = crate::connect_migrate_and_bootstrap(&pg_url).await.unwrap();
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let rt = Arc::new(AppRuntime::new(db, key));

    let tmp = TempDir::new().unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let root = tmp.path().join(format!("tv_daily_{tag}"));
    std::fs::create_dir_all(&root).unwrap();

    let template = rt
        .quality
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "TV — Daily & Broadcast")
        .unwrap();
    let daily_temp = rt
        .quality
        .create_profile(crate::quality::SaveQualityProfileInput {
            default_label: None,
            name: format!("PG Daily {tag}"),
            media_type: marquee_domain::VirtualMediaType::Series,
            language: "any".to_string(),
            mode: template.mode,
            upgrade_allowed: true,
            cutoff_quality: template.cutoff_quality,
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: template.qualities,
            format_scores: template.format_scores,
            simple_config: template.simple_config,
        })
        .await
        .unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: format!("PG TV Daily {tag}"),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: Some(daily_temp.id),
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let rt1 = Arc::clone(&rt);
    let rt2 = Arc::clone(&rt);
    let lib_id = lib.id;
    let pid = daily_temp.id;
    let (r_upd, r_del) = tokio::join!(
        async move {
            rt1.libraries
                .update(
                    lib_id,
                    UpdateLibraryInput {
                        default_daily_quality_profile_id: Some(None),
                        ..Default::default()
                    },
                )
                .await
        },
        async move { rt2.quality.delete_profile(pid).await }
    );
    assert!(r_upd.is_ok(), "library update failed: {r_upd:?}");
    assert!(r_del.is_ok(), "profile delete failed: {r_del:?}");
}
