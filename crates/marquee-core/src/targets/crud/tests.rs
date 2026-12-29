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
