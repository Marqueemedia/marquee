use std::collections::BTreeMap;
use std::sync::Arc;

use marquee_core::{
    AppRuntime, CoreError, CreateLibraryInput, CreateRoutingRuleInput, CreateVersionTargetInput,
    ImportFileRequest, ImportMode, MoveCollisionAction, MoveTargetRequest,
    OUTBOX_TOPIC_MEDIA_SERVER_REFRESH, ReconcilePreviewFilter, SaveQualityProfileInput,
    UpdateVersionTargetInput, UpsertMovieInput, VersionsSettings,
};
use marquee_db::entities::{activity_history, outbox_events};
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    CollisionLevel, ExternalIdProvider, HdrMatchMode, ImportConflictPolicy, MediaType,
    MinimumAvailability, MonitorPreset, ProfileMode, RoutingConditions, RoutingMode,
    ScanProfileMode, SourceKind, VersionFolderLayout, VirtualMediaType,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime_without_ffprobe("routing_phase3.sqlite", false).await
}

async fn setup_two_movie_libraries(
    rt: &AppRuntime,
    dir: &TempDir,
) -> (
    marquee_core::LibraryView,
    marquee_core::RootFolderView,
    marquee_core::LibraryView,
    marquee_core::RootFolderView,
) {
    let std_dir = dir.path().join("movies");
    let uhd_dir = dir.path().join("movies-4k");
    std::fs::create_dir_all(&std_dir).unwrap();
    std::fs::create_dir_all(&uhd_dir).unwrap();

    let std_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let std_rf = rt
        .libraries
        .add_root_folder(std_lib.id, &std_dir.to_string_lossy(), true)
        .await
        .unwrap();

    let uhd_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "4K Movies".to_string(),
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let uhd_rf = rt
        .libraries
        .add_root_folder(uhd_lib.id, &uhd_dir.to_string_lossy(), true)
        .await
        .unwrap();

    (std_lib, std_rf, uhd_lib, uhd_rf)
}

async fn create_movie_item(rt: &AppRuntime, title: &str, tmdb_id: &str) -> marquee_core::MediaItemDetail {
    rt.catalog
        .upsert_movie(UpsertMovieInput {
            title: title.to_string(),
            year: Some(2021),
            overview: None,
            runtime_mins: Some(155),
            status: Some("Released".to_string()),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            poster_url: None,
            backdrop_url: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, tmdb_id.to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn routing_rule_crud_reorder_and_settings() {
    let (dir, rt) = test_runtime().await;
    let (_std_lib, _std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let tag_4k = rt.tags.create("4k-route").await.unwrap();
    let tag_kids = rt.tags.create("kids-route").await.unwrap();

    // Settings default to SharedFolder and persist updates.
    let initial = rt.routing.get_settings().await.unwrap();
    assert_eq!(initial.folder_layout, VersionFolderLayout::SharedFolder);
    let updated_settings = rt
        .routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SeparateFolders,
            default_label_from_library: true,
        })
        .await
        .unwrap();
    assert_eq!(
        updated_settings.folder_layout,
        VersionFolderLayout::SeparateFolders
    );

    // Reject empty conditions.
    let empty_err = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Empty".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: None,
            conditions: RoutingConditions::default(),
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(empty_err, CoreError::Validation { .. }));

    // Create two rules and reorder them.
    let r1 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Rule A".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k.id],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let r2 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Rule B".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag_kids.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let reordered = rt.routing.reorder_rules(vec![r2.id, r1.id]).await.unwrap();
    assert_eq!(reordered[0].id, r2.id);
    assert_eq!(reordered[1].id, r1.id);
    assert!(reordered[0].priority < reordered[1].priority);

    rt.routing.delete_rule(r1.id).await.unwrap();
    assert_eq!(rt.routing.list_rules().await.unwrap().len(), 1);
}

#[tokio::test]
async fn move_target_moves_files_sidecars_and_enqueues_dual_outbox() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let movie = create_movie_item(&rt, "Dune", "438631").await;

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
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

    // Seed an owned video file + matching .srt sidecar in the source library.
    let old_dir = std::path::Path::new(&std_rf.path).join("Dune (2021)");
    std::fs::create_dir_all(&old_dir).unwrap();
    let old_mkv = old_dir.join("Dune.2021.2160p.WEB-DL.mkv");
    let old_srt = old_dir.join("Dune.2021.2160p.WEB-DL.en.srt");
    std::fs::write(&old_mkv, b"fake-4k-video-bytes").unwrap();
    std::fs::write(&old_srt, b"1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();

    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: target.summary.id,
            relative_path: "Dune.2021.2160p.WEB-DL.mkv".to_string(),
            size_bytes: 19,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: Some("x265".to_string()),
            hdr_format: Some("HDR10".to_string()),
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-2160p".to_string()),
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

    let res = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: Some("4K".to_string()),
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(res.new_library_id, uhd_lib.id);
    assert_eq!(res.new_root_folder_id, uhd_rf.id);
    assert_eq!(res.files_moved, 1);

    let new_dir = std::path::Path::new(&uhd_rf.path).join("Dune (2021)");
    assert!(new_dir.join("Dune.2021.2160p.WEB-DL.mkv").exists());
    assert!(new_dir.join("Dune.2021.2160p.WEB-DL.en.srt").exists());
    assert!(!old_mkv.exists());
    assert!(!old_dir.exists(), "empty old folder should be pruned");

    // Verify activity_history 'relocated' event and dual outbox_events.
    let conn = rt.db.read().conn();
    let hist = activity_history::Entity::find()
        .filter(activity_history::Column::VersionTargetId.eq(target.summary.id.as_i64()))
        .filter(activity_history::Column::EventType.eq("relocated"))
        .all(conn)
        .await
        .unwrap();
    assert_eq!(hist.len(), 1);

    let outbox = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
        .all(conn)
        .await
        .unwrap();
    assert_eq!(outbox.len(), 2, "expected distinct delete + import outbox refresh events");
    let events: Vec<String> = outbox
        .iter()
        .filter_map(|e| {
            serde_json::from_str::<serde_json::Value>(&e.payload_json)
                .ok()
                .and_then(|v| v.get("event")?.as_str().map(str::to_string))
        })
        .collect();
    assert!(events.contains(&"delete".to_string()));
    assert!(events.contains(&"import".to_string()));
}

#[tokio::test]
async fn move_target_collision_policies_fail_keep_both_and_replace_existing() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let recycle_dir = dir.path().join("recycle");
    std::fs::create_dir_all(&recycle_dir).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let movie = create_movie_item(&rt, "Blade Runner 2049", "335984").await;

    // Existing sibling in 4K library with its own file.
    let existing_4k = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: uhd_lib.id,
            root_folder_id: uhd_rf.id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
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
    let uhd_movie_dir = std::path::Path::new(&uhd_rf.path).join("Blade Runner 2049 (2017)");
    std::fs::create_dir_all(&uhd_movie_dir).unwrap();
    std::fs::write(uhd_movie_dir.join("movie.mkv"), b"existing-4k-copy").unwrap();
    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: existing_4k.summary.id,
            relative_path: "movie.mkv".to_string(),
            size_bytes: 16,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // Incoming target in Standard library with the same filename.
    let incoming = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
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
    let std_movie_dir = std::path::Path::new(&std_rf.path).join("Blade Runner 2049 (2017)");
    std::fs::create_dir_all(&std_movie_dir).unwrap();
    std::fs::write(std_movie_dir.join("movie.mkv"), b"incoming-copy").unwrap();
    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: incoming.summary.id,
            relative_path: "movie.mkv".to_string(),
            size_bytes: 13,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // 1. Fail policy rejects collision.
    let err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: incoming.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)));

    // 2. KeepBoth disambiguates label + filename without clobbering existing sibling's file.
    let keep_res = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: incoming.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::KeepBoth,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_ne!(keep_res.label, "Default");
    assert_eq!(
        std::fs::read(uhd_movie_dir.join("movie.mkv")).unwrap(),
        b"existing-4k-copy"
    );
    let moved_detail = rt.targets.get_target(incoming.summary.id).await.unwrap();
    assert_ne!(moved_detail.files[0].relative_path, "movie.mkv");

    // 3. ReplaceExisting atomically deletes the replaced sibling and recycles its file post-commit.
    let third = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Remux".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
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
    let rep_res = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: third.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: existing_4k.summary.id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(rep_res.replaced_target_id, Some(existing_4k.summary.id));
    assert!(rt.targets.get_target(existing_4k.summary.id).await.is_err());
    assert!(
        !uhd_movie_dir.join("movie.mkv").exists(),
        "replaced sibling's file should be moved to recycle bin post-commit"
    );
}

#[tokio::test]
async fn update_target_retag_produces_routing_suggestion_and_auto_move() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let tag_4k = rt.tags.create("4k-tag").await.unwrap();
    let tag_auto = rt.tags.create("auto-move-tag").await.unwrap();
    let movie = create_movie_item(&rt, "Interstellar", "157336").await;

    let rule_suggest = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Suggest 4K".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let _rule_auto = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Auto-move 4K".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag_auto.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: true,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Interstellar (2014)".to_string(),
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

    // Retagging with tag_4k returns a suggestion without auto-moving.
    let updated = rt
        .targets
        .update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_4k.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let suggestion = updated
        .routing_suggestion
        .expect("expected routing_suggestion");
    assert_eq!(suggestion.matched_rule_id, rule_suggest.id);
    assert_eq!(suggestion.dest_library_id, uhd_lib.id);
    assert_eq!(suggestion.collision_level, CollisionLevel::None);
    assert!(suggestion.auto_move_job_id.is_none());

    // Retagging with tag_auto enqueues a JOB_TARGET_MOVE automatically.
    let updated_auto = rt
        .targets
        .update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_auto.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let auto_sug = updated_auto
        .routing_suggestion
        .expect("expected auto-move routing_suggestion");
    assert!(auto_sug.auto_move_job_id.is_some());

    // Pinned targets never receive routing suggestions.
    let pinned_updated = rt
        .targets
        .update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                routing_mode: Some(RoutingMode::Pinned),
                tag_ids: Some(vec![tag_4k.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(pinned_updated.routing_suggestion.is_none());
}

#[tokio::test]
async fn import_file_single_hop_relocation_and_preview_reconcile() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let movie = create_movie_item(&rt, "Arrival", "329865").await;

    let prof_any = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            language: "any".to_string(),
            name: "Any Movie".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "WEBDL-2160p".to_string(),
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

    // Create a 4K HDR routing rule with relocate_on_import = true.
    let uhd_rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K HDR -> 4K Movies".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::HdrOnly,
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Target starts in Standard Movies library with routing_mode = Auto.
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: Some(prof_any.id),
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

    // Import a 2160p HDR10 file -> should relocate directly into 4K Movies in one hop.
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let src_file = dl_dir.join("Arrival.2016.2160p.WEB-DL.HDR10.x265-GRP.mkv");
    std::fs::write(&src_file, b"arrival-4k-hdr10-bytes").unwrap();

    rt.importer
        .import_file(ImportFileRequest {
            version_target_id: target.summary.id,
            source_path: src_file.clone(),
            source_title: Some("Arrival.2016.2160p.WEB-DL.HDR10.x265-GRP".to_string()),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let relocated = rt.targets.get_target(target.summary.id).await.unwrap();
    assert_eq!(relocated.summary.library_id, uhd_lib.id);
    assert_eq!(relocated.summary.root_folder_id, uhd_rf.id);
    assert_eq!(relocated.summary.routed_by_rule_id, Some(uhd_rule.id));
    assert_eq!(relocated.files.len(), 1);
    let expected_dest = std::path::Path::new(&uhd_rf.path)
        .join("Arrival (2016)")
        .join(&relocated.files[0].relative_path);
    assert!(expected_dest.exists());

    // Now test preview_reconcile with a drifted second movie in Standard Movies (auto vs pinned).
    let movie2 = create_movie_item(&rt, "Mad Max Fury Road", "76341").await;
    let drifted = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie2.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Mad Max Fury Road (2015)".to_string(),
            quality_profile_id: Some(prof_any.id),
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
    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: drifted.summary.id,
            relative_path: "madmax.mkv".to_string(),
            size_bytes: 100,
            part_number: None,
            resolution: Some("2160p".to_string()),
            video_codec: Some("x265".to_string()),
            hdr_format: Some("DV HDR10".to_string()),
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    let preview = rt
        .routing
        .preview_reconcile(ReconcilePreviewFilter::default())
        .await
        .unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].version_target_id, drifted.summary.id);
    assert_eq!(preview[0].dest_library_id, uhd_lib.id);
    assert_eq!(preview[0].collision.level, CollisionLevel::None);
}

#[tokio::test]
async fn target_service_security_and_safety_guards() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;

    // Create a Series library to verify cross-media-type move rejection.
    let series_dir = dir.path().join("series");
    std::fs::create_dir_all(&series_dir).unwrap();
    let series_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Series".to_string(),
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            default_tag_ids: vec![],
            root_folders: vec![],
        })
        .await
        .unwrap();
    let series_rf = rt
        .libraries
        .add_root_folder(series_lib.id, series_dir.to_str().unwrap(), true)
        .await
        .unwrap();

    let movie = create_movie_item(&rt, "Blade Runner 2049", "335984").await;
    let old_dir = std::path::Path::new(&std_rf.path).join("Blade Runner 2049 (2017)");
    std::fs::create_dir_all(&old_dir).unwrap();
    let mkv_path = old_dir.join("Blade.Runner.2049.mkv");
    std::fs::write(&mkv_path, b"fake-video-bytes").unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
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

    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: target.summary.id,
            relative_path: "Blade.Runner.2049.mkv".to_string(),
            size_bytes: 16,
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
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // 1. Pre-cancelled token aborts move_target with Conflict.
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let cancel_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            cancelled,
        )
        .await
        .unwrap_err();
    assert!(matches!(cancel_err, CoreError::Conflict(_)));

    // 2. Cross-media-type destination library is rejected with Validation.
    let mismatch_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: series_lib.id,
                dest_root_folder_id: series_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(mismatch_err, CoreError::Validation { .. }));

    // 3. Mismatched root folder (belongs to std_lib, not uhd_lib) is rejected.
    let wrong_rf_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: std_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong_rf_err, CoreError::Validation { .. }));

    // 4. read_only_mode blocks both move_target(move_files=true) and delete_target(delete_files=true).
    let mut ro_cfg = MediaManagementConfig::preset_trash();
    ro_cfg.use_ffprobe = false;
    ro_cfg.read_only_mode = true;
    rt.importer
        .update_media_management_config(ro_cfg)
        .await
        .unwrap();

    let ro_move_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(ro_move_err, CoreError::Forbidden(_)));
    assert!(mkv_path.exists(), "read_only_mode must not touch disk files");

    let ro_del_err = rt
        .targets
        .delete_target(target.summary.id, true, false)
        .await
        .unwrap_err();
    assert!(matches!(ro_del_err, CoreError::Forbidden(_)));
    assert!(mkv_path.exists(), "read_only_mode must not delete disk files");

    // 5. Bulk update > 500 targets is rejected to prevent SQLite write-lock starvation.
    let too_many: Vec<marquee_domain::VersionTargetId> = (1..=501)
        .map(marquee_domain::VersionTargetId::new)
        .collect();
    let bulk_err = rt
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: too_many,
            label: None,
            monitored: Some(false),
            quality_profile_id: None,
            root_folder_id: None,
            minimum_availability: None,
            add_tag_ids: vec![],
            remove_tag_ids: vec![],
        })
        .await
        .unwrap_err();
    assert!(matches!(bulk_err, CoreError::Validation { .. }));
}

#[tokio::test]
async fn routing_audit_auto_priority_after_delete_and_condition_normalization() {
    let (_tmp, rt) = test_runtime().await;
    let lib_dir = _tmp.path().join("movies-routing-audit");
    std::fs::create_dir_all(&lib_dir).unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Routing Audit".to_string(),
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
            root_folders: vec![lib_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_id = lib.root_folders[0].id;

    // 1. Auto-priority must use MAX(priority)+10 so deleting an earlier rule never causes a collision.
    let r1 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Rule A".to_string(),
            priority: None,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib.id,
            target_root_folder_id: rf_id,
            default_label: None,
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string(), "2160P".to_string()],
                original_languages: vec!["JA".to_string(), "ja".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    assert_eq!(r1.priority, 10);
    assert_eq!(r1.conditions.resolutions, vec!["2160p"]);
    assert_eq!(r1.conditions.original_languages, vec!["ja"]);

    let r2 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Rule B".to_string(),
            priority: None,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib.id,
            target_root_folder_id: rf_id,
            default_label: None,
            conditions: RoutingConditions {
                resolutions: vec!["1080p".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    assert_eq!(r2.priority, 20);

    rt.routing.delete_rule(r1.id).await.unwrap();

    let r3 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Rule C".to_string(),
            priority: None,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib.id,
            target_root_folder_id: rf_id,
            default_label: Some("進".repeat(40)),
            conditions: RoutingConditions {
                resolutions: vec!["720p".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    assert_eq!(
        r3.priority, 30,
        "new rule after deletion must get MAX(priority)+10 rather than colliding at 20"
    );
    assert_eq!(r3.default_label.as_deref().map(|s| s.chars().count()), Some(40));

    // 2. Control chars in rule name or label are rejected.
    let bad_name = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Bad\nRule".to_string(),
            priority: None,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib.id,
            target_root_folder_id: rf_id,
            default_label: None,
            conditions: RoutingConditions {
                resolutions: vec!["1080p".to_string()],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await;
    assert!(matches!(bad_name, Err(CoreError::Validation { .. })));
}

#[tokio::test]
async fn filesystem_safety_audit_regressions() {
    let (_dir, rt) = test_runtime().await;
    let base = _dir.path();
    let media_dir = base.join("media");
    let movies_dir = media_dir.join("movies");
    let movies_4k_dir = media_dir.join("movies-4k");
    let recycle_dir = base.join("recycle");
    let downloads_dir = base.join("downloads");
    std::fs::create_dir_all(&movies_dir).unwrap();
    std::fs::create_dir_all(&movies_4k_dir).unwrap();
    std::fs::create_dir_all(&recycle_dir).unwrap();
    std::fs::create_dir_all(&downloads_dir).unwrap();

    // Create two movie libraries.
    let lib_hd = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies HD Safety".to_string(),
            media_type: MediaType::Movie,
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
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_hd = lib_hd.root_folders[0].id;

    let lib_4k = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 4K Safety".to_string(),
            media_type: MediaType::Movie,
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
            root_folders: vec![movies_4k_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf_4k = lib_4k.root_folders[0].id;

    // 1. Finding #3: recycle_bin_path equal to or ancestor of a root folder is rejected.
    let mut bad_mm = rt.importer.get_media_management_config().await.unwrap();
    bad_mm.recycle_bin_path = Some(media_dir.to_string_lossy().to_string());
    assert!(
        matches!(
            rt.importer.update_media_management_config(bad_mm.clone()).await,
            Err(CoreError::Validation { .. })
        ),
        "ancestor recycle_bin_path must be rejected"
    );
    bad_mm.recycle_bin_path = Some(movies_dir.to_string_lossy().to_string());
    assert!(
        matches!(
            rt.importer.update_media_management_config(bad_mm).await,
            Err(CoreError::Validation { .. })
        ),
        "equal recycle_bin_path must be rejected"
    );

    // Valid recycle bin succeeds; adding a root folder inside it is rejected.
    let mut mm = rt.importer.get_media_management_config().await.unwrap();
    mm.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    mm.delete_empty_folders = false;
    mm.rename_movies = false;
    mm.use_ffprobe = false;
    rt.importer.update_media_management_config(mm).await.unwrap();

    let nested_in_bin = recycle_dir.join("movies-inside-bin");
    std::fs::create_dir_all(&nested_in_bin).unwrap();
    assert!(
        matches!(
            rt.libraries
                .add_root_folder(lib_hd.id, &nested_in_bin.to_string_lossy(), false)
                .await,
            Err(CoreError::Validation { .. })
        ),
        "root folder inside recycle_bin_path must be rejected"
    );

    // 2. Finding #1: Standalone movie file sibling retirement during import-time relocation
    // must retire ONLY the movie file and NEVER move the library root folder into recycle_bin_path.
    let bystander_movie = movies_4k_dir.join("Bystander.2020.mkv");
    std::fs::write(&bystander_movie, b"bystander-content").unwrap();
    let standalone_sibling = movies_4k_dir.join("Dune.2021.1080p.mkv");
    std::fs::write(&standalone_sibling, b"old-standalone-content").unwrap();

    let item = rt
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
            synced_now: false,
        })
        .await
        .unwrap();

    // Target A in 4K library is a standalone movie file right in `movies_4k_dir`.
    let sib_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_4k.id,
            root_folder_id: rf_4k,
            label: "4K Standalone".to_string(),
            folder_path: standalone_sibling.to_string_lossy().to_string(),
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
    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: sib_target.summary.id,
            relative_path: "Dune.2021.1080p.mkv".to_string(),
            size_bytes: 22,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("x265".to_string()),
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: None,
            edition: None,
            original_filename: Some("Dune.2021.1080p.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // Target B in HD library with routing rule that relocates 2160p -> lib_4k replacing existing sibling.
    let hd_folder = movies_dir.join("Dune (2021)");
    std::fs::create_dir_all(&hd_folder).unwrap();
    let hd_target = rt
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib_hd.id,
                root_folder_id: rf_hd,
                label: "HD".to_string(),
                folder_path: hd_folder.to_string_lossy().to_string(),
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
            },
            RoutingMode::Auto,
            None,
        )
        .await
        .unwrap();

    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K Movies Replace".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_4k.id,
            target_root_folder_id: rf_4k,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::ReplaceExisting,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();

    let incoming_4k = downloads_dir.join("Dune.2021.2160p.WEB-DL.x265.mkv");
    std::fs::write(&incoming_4k, b"new-4k-video-content").unwrap();
    let import_res = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: incoming_4k,
            version_target_id: hd_target.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Dune.2021.2160p.WEB-DL.x265.mkv".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    assert!(
        movies_4k_dir.is_dir(),
        "4K library root folder MUST remain intact on disk"
    );
    assert!(
        bystander_movie.is_file(),
        "bystander movie in same root folder MUST remain untouched"
    );
    assert!(
        !standalone_sibling.exists(),
        "standalone replaced sibling file should have been moved to recycle bin"
    );
    assert!(
        import_res.recycled_paths.iter().any(|p| p.is_file()),
        "only the replaced movie file should be recycled"
    );

    // 3. Finding #4: move_target refuses to overwrite an untracked destination file on disk,
    // and respects delete_empty_folders = false when moving cleanly.
    let src_move_dir = movies_dir.join("Interstellar (2014)");
    let dst_move_dir = movies_4k_dir.join("Interstellar (2014)");
    std::fs::create_dir_all(&src_move_dir).unwrap();
    std::fs::create_dir_all(&dst_move_dir).unwrap();
    let src_video = src_move_dir.join("Interstellar.2014.mkv");
    let untracked_dst = dst_move_dir.join("Interstellar.2014.mkv");
    std::fs::write(&src_video, b"source-interstellar").unwrap();
    std::fs::write(&untracked_dst, b"precious-untracked-file").unwrap();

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
            synced_now: false,
        })
        .await
        .unwrap();

    let move_tgt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item2.id,
            library_id: lib_hd.id,
            root_folder_id: rf_hd,
            label: "HD".to_string(),
            folder_path: src_move_dir.to_string_lossy().to_string(),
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
    rt.targets
        .upsert_media_file(marquee_core::UpsertMediaFileInput {
            version_target_id: move_tgt.summary.id,
            relative_path: "Interstellar.2014.mkv".to_string(),
            size_bytes: 19,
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
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // Attempt move onto untracked existing file -> must fail with Conflict without overwriting!
    let overwrite_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: move_tgt.summary.id,
                dest_library_id: lib_4k.id,
                dest_root_folder_id: rf_4k,
                dest_folder_path: Some(dst_move_dir.to_string_lossy().to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        matches!(overwrite_err, Err(CoreError::Conflict(_))),
        "move_target must refuse to overwrite an untracked file on disk"
    );
    assert_eq!(
        std::fs::read(&untracked_dst).unwrap(),
        b"precious-untracked-file"
    );
    assert!(src_video.is_file());

    // Remove untracked file and perform clean move; delete_empty_folders = false must preserve src_move_dir.
    std::fs::remove_file(&untracked_dst).unwrap();
    rt.targets
        .move_target(
            MoveTargetRequest {
                version_target_id: move_tgt.summary.id,
                dest_library_id: lib_4k.id,
                dest_root_folder_id: rf_4k,
                dest_folder_path: Some(dst_move_dir.to_string_lossy().to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(dst_move_dir.join("Interstellar.2014.mkv").is_file());
    assert!(
        src_move_dir.is_dir(),
        "source folder must be preserved when delete_empty_folders is false"
    );

    // 4. Finding #5: remove_queue_item blocks delete_files=true when read_only_mode is enabled.
    let mut ro = rt.importer.get_media_management_config().await.unwrap();
    ro.read_only_mode = true;
    rt.importer.update_media_management_config(ro).await.unwrap();
    let ro_err = rt
        .acquisition
        .remove_queue_item(marquee_domain::DownloadClientId::new(1), "abc123", true, false)
        .await;
    assert!(
        matches!(ro_err, Err(CoreError::Forbidden(_))),
        "remove_queue_item(delete_files=true) must be blocked in read_only_mode"
    );
}

#[tokio::test]
async fn deleting_sole_tag_on_routing_rule_auto_disables_rule_and_fails_closed() {
    let (dir, rt) = test_runtime().await;
    let (_std_lib, _std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let tag = rt.tags.create("sole-routing-tag").await.unwrap();

    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Sole Tag Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag.id],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    assert!(rule.enabled);

    // Deleting the sole referenced tag must auto-disable the emptied routing rule.
    rt.tags.delete(tag.id).await.unwrap();
    let after = rt.routing.get_rule(rule.id).await.unwrap();
    assert!(!after.enabled, "emptied routing rule must be auto-disabled");
    assert!(after.conditions.is_empty());

    // Even if re-evaluated via domain with enabled=true, an empty rule fails closed.
    let mut forced_enabled = after.to_spec();
    forced_enabled.enabled = true;
    let eval = marquee_domain::evaluate_routing_rules(
        &[forced_enabled],
        &marquee_domain::RoutingEvalContext {
            stage: marquee_domain::RoutingStage::Add,
            media_type: MediaType::Movie,
            tag_ids: &[],
            genre_ids: &[],
            quality_profile_id: None,
            profile_strict_resolutions: &[],
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: None,
            original_language: None,
            edition: None,
        },
    );
    assert_eq!(eval.matched_rule_id, None);
    assert_eq!(
        eval.trace[0].skipped_reason.as_deref(),
        Some("empty_conditions")
    );
}

#[tokio::test]
async fn standalone_movie_keep_both_updates_folder_path_and_relative_path() {
    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let movie = create_movie_item(&rt, "Inception", "27205").await;

    // Put routing into SharedFolder layout so KeepBoth allows matching base filename on disk
    // and relies on file-level disambiguation during transfer_target_files_on_disk.
    rt.routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SharedFolder,
            ..Default::default()
        })
        .await
        .unwrap();

    // Existing standalone movie file in destination 4K library.
    let uhd_file = std::path::Path::new(&uhd_rf.path).join("Inception (2010).mkv");
    std::fs::write(&uhd_file, b"existing-uhd-standalone").unwrap();
    let existing = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: uhd_lib.id,
            root_folder_id: uhd_rf.id,
            label: "1080p".to_string(),
            folder_path: "Inception (2010).mkv".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    rt.scanner
        .scan_target(
            existing.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // Moving standalone movie file with identical filename from Standard library.
    let std_file = std::path::Path::new(&std_rf.path).join("Inception (2010).mkv");
    std::fs::write(&std_file, b"moving-4k-standalone-bytes").unwrap();
    let moving = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "4K".to_string(),
            folder_path: "Inception (2010).mkv".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    rt.scanner
        .scan_target(
            moving.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let moved = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: moving.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::KeepBoth,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(moved.files_moved, 1);
    assert_eq!(moved.new_folder_path, "Inception (2010) [4K].mkv");

    // Verify DB folder_path AND media_files.relative_path both point to the disambiguated file.
    let moved_view = rt.targets.get_target(moving.summary.id).await.unwrap();
    assert_eq!(moved_view.summary.folder_path, "Inception (2010) [4K].mkv");
    assert_eq!(moved_view.files.len(), 1);
    assert_eq!(moved_view.files[0].relative_path, "Inception (2010) [4K].mkv");

    let disambig_path = std::path::Path::new(&uhd_rf.path).join("Inception (2010) [4K].mkv");
    assert!(disambig_path.exists());
    assert_eq!(
        std::fs::read(&disambig_path).unwrap(),
        b"moving-4k-standalone-bytes"
    );
    assert_eq!(
        std::fs::read(&uhd_file).unwrap(),
        b"existing-uhd-standalone",
        "existing sibling standalone file must remain untouched"
    );

    // Rescanning the moved target must see the file unchanged with zero pruning.
    let rescan = rt
        .scanner
        .scan_target(
            moving.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(rescan.files_scanned, 1);
    assert_eq!(rescan.files_unchanged, 1);
    assert_eq!(rescan.files_pruned, 0);
}

#[tokio::test]
async fn relocation_blocks_submitting_and_relocating_downloads_on_moving_and_replaced_targets() {
    use marquee_db::entities::tracked_downloads;
    use sea_orm::{ActiveModelTrait, Set};

    let (dir, rt) = test_runtime().await;
    let (std_lib, std_rf, uhd_lib, uhd_rf) = setup_two_movie_libraries(&rt, &dir).await;
    let movie = create_movie_item(&rt, "Tenet", "577922").await;

    let moving = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: std_lib.id,
            root_folder_id: std_rf.id,
            label: "Default".to_string(),
            folder_path: "Tenet (2020)".to_string(),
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

    let sibling = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: uhd_lib.id,
            root_folder_id: uhd_rf.id,
            label: "4K".to_string(),
            folder_path: "Tenet (2020)".to_string(),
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

    let insert_td = |target_id: i64, state: &'static str| {
        let db = rt.db.clone();
        async move {
            let now = chrono::Utc::now().fixed_offset();
            db.write_tx(|tx| {
                Box::pin(async move {
                    let row = tracked_downloads::ActiveModel {
                        version_target_id: Set(Some(target_id)),
                        protocol: Set("torrent".to_string()),
                        release_title: Set(format!("Tenet.{state}.mkv")),
                        state: Set(state.to_string()),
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
            .unwrap()
        }
    };

    // 1. Active import/relocation in "importing" and "relocating" blocks move_target.
    for state in ["importing", "relocating"] {
        let td_id = insert_td(moving.summary.id.as_i64(), state).await;
        let err = rt
            .targets
            .move_target(
                MoveTargetRequest {
                    version_target_id: moving.summary.id,
                    dest_library_id: uhd_lib.id,
                    dest_root_folder_id: uhd_rf.id,
                    dest_folder_path: None,
                    new_label: None,
                    new_edition: None,
                    new_tag_ids: None,
                    move_files: false,
                    collision_action: MoveCollisionAction::KeepBoth,
                    routing_mode: None,
                    routed_by_rule_id: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect_err("active download on moving target must block relocation");
        assert!(
            matches!(err, CoreError::Conflict(_)),
            "expected Conflict for state {state}, got {err:?}"
        );
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    tracked_downloads::Entity::delete_by_id(td_id).exec(tx).await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
            .unwrap();
    }

    // 2. Active download in "submitting" / "relocating" on replaced sibling blocks ReplaceExisting
    // in BOTH TargetService::move_target AND ImportService::import_file!
    let _rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K Replace".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: uhd_lib.id,
            target_root_folder_id: uhd_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::ReplaceExisting,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let sib_td_id = insert_td(sibling.summary.id.as_i64(), "relocating").await;

    let rep_err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: moving.summary.id,
                dest_library_id: uhd_lib.id,
                dest_root_folder_id: uhd_rf.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: sibling.summary.id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("active download on replace_target_id must block ReplaceExisting move");
    assert!(matches!(rep_err, CoreError::Conflict(_)));

    // Import-time ReplaceExisting must skip relocation and keep current library when sibling has active download.
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let src_file = dl_dir.join("Tenet.2020.2160p.WEB-DL.x265-GRP.mkv");
    std::fs::write(&src_file, b"tenet-4k-bytes").unwrap();

    rt.importer
        .import_file(ImportFileRequest {
            version_target_id: moving.summary.id,
            source_path: src_file,
            source_title: Some("Tenet.2020.2160p.WEB-DL.x265-GRP".to_string()),
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let moving_after = rt.targets.get_target(moving.summary.id).await.unwrap();
    assert_eq!(
        moving_after.summary.library_id, std_lib.id,
        "import-time replace_existing must keep current library while sibling has active download"
    );
    assert!(
        rt.targets.get_target(sibling.summary.id).await.is_ok(),
        "sibling target with active download must NOT be deleted"
    );

    // Clean up tracked download row and verify concurrent move + scan serializes cleanly.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::Entity::delete_by_id(sib_td_id)
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let rt1 = Arc::clone(&rt);
    let rt2 = Arc::clone(&rt);
    let tid = moving.summary.id;
    let uhd_lib_id = uhd_lib.id;
    let uhd_rf_id = uhd_rf.id;
    let sib_id = sibling.summary.id;

    let (move_res, scan_res) = tokio::join!(
        rt1.targets.move_target(
            MoveTargetRequest {
                version_target_id: tid,
                dest_library_id: uhd_lib_id,
                dest_root_folder_id: uhd_rf_id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: sib_id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        ),
        rt2.scanner.scan_target(
            tid,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        ),
    );
    let moved = move_res.expect("move_target succeeds");
    assert_eq!(moved.files_moved, 1);
    let scanned = scan_res.expect("concurrent scan_target succeeds without racing");
    assert_eq!(
        scanned.files_pruned, 0,
        "serialized concurrent scan must never prune moving target's file"
    );
    let final_view = rt.targets.get_target(tid).await.unwrap();
    assert_eq!(final_view.files.len(), 1);
}

#[tokio::test]
async fn standalone_move_files_false_replace_preserves_surviving_file_and_sidecars() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "SoloFilm", "777111").await;

    let file_path = std::path::PathBuf::from(&rf_a.path).join("SoloFilm (2024).mkv");
    let sc_path = std::path::PathBuf::from(&rf_a.path).join("SoloFilm (2024).en.srt");
    std::fs::write(&file_path, b"solo-movie-bytes").unwrap();
    std::fs::write(&sc_path, b"1\n00:00:01,000 --> 00:00:02,000\nHi\n").unwrap();

    let t_a = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "SoloFilm (2024).mkv".to_string(),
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
    rt.scanner
        .scan_target(
            t_a.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let t_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "4K".to_string(),
            folder_path: "SoloFilm (2024) - Old.mkv".to_string(),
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
    // Simulate a duplicate/pre-existing target pointing at the same standalone movie file.
    {
        use marquee_db::entities::version_targets;
        use sea_orm::ActiveModelTrait;
        use sea_orm::sea_query::Expr;
        let rep_id = t_b.summary.id.as_i64();
        let src_file_row = rt
            .targets
            .get_target(t_a.summary.id)
            .await
            .unwrap()
            .files[0]
            .clone();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    version_targets::Entity::update_many()
                        .col_expr(
                            version_targets::Column::FolderPath,
                            Expr::value("SoloFilm (2024).mkv"),
                        )
                        .filter(version_targets::Column::Id.eq(rep_id))
                        .exec(tx)
                        .await?;
                    marquee_db::entities::media_files::ActiveModel {
                        version_target_id: sea_orm::Set(rep_id),
                        relative_path: sea_orm::Set(src_file_row.relative_path),
                        size_bytes: sea_orm::Set(src_file_row.size_bytes),
                        discovered_at: sea_orm::Set(chrono::Utc::now().fixed_offset()),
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

    rt.targets
        .move_target(
            MoveTargetRequest {
                version_target_id: t_a.summary.id,
                dest_library_id: lib_a.id,
                dest_root_folder_id: rf_a.id,
                dest_folder_path: Some("SoloFilm (2024).mkv".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: t_b.summary.id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("standalone move_files: false ReplaceExisting succeeds");

    assert!(
        file_path.exists(),
        "surviving standalone movie file must NEVER be deleted by ReplaceExisting cleanup"
    );
    assert!(
        sc_path.exists(),
        "surviving standalone movie sidecar must NEVER be deleted by ReplaceExisting cleanup"
    );
    let _ = (lib_b, rf_b);
}

#[tokio::test]
async fn standalone_movie_renamed_dest_folder_updates_relative_path() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "Inception", "27205").await;

    let src = std::path::PathBuf::from(&rf_a.path).join("Inception (2010).mkv");
    std::fs::write(&src, b"inception-bytes").unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "Inception (2010).mkv".to_string(),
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
    rt.scanner
        .scan_target(
            target.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let moved = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b.id,
                dest_folder_path: Some("Inception (2010) - 4K.mkv".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("standalone rename move succeeds");
    assert_eq!(moved.new_folder_path, "Inception (2010) - 4K.mkv");

    let after = rt.targets.get_target(target.summary.id).await.unwrap();
    assert_eq!(after.files.len(), 1);
    assert_eq!(
        after.files[0].relative_path,
        "Inception (2010) - 4K.mkv",
        "media_files.relative_path must follow renamed standalone dest_folder_path"
    );
    assert!(std::path::PathBuf::from(&rf_b.path).join("Inception (2010) - 4K.mkv").exists());
}

#[tokio::test]
async fn relocation_rejects_cross_item_folder_and_replace_existing_queued_download() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item_a = create_movie_item(&rt, "Movie A", "11001").await;
    let item_b = create_movie_item(&rt, "Movie B", "11002").await;

    let t_a = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_a.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "Movie A (2024)".to_string(),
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
    let _t_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_b.id,
            library_id: lib_b.id,
            root_folder_id: rf_b.id,
            label: "1080p".to_string(),
            folder_path: "Movie B (2024)".to_string(),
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

    // 1. Cross-item folder collision must be rejected with Conflict.
    let err = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: t_a.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b.id,
                dest_folder_path: Some("Movie B (2024)".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("cross-item folder hijack must fail");
    assert!(matches!(err, CoreError::Conflict(_)));

    // 2. ReplaceExisting must reject replaced sibling with submitting/queued/downloading download.
    let t_a_sib = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item_a.id,
            library_id: lib_b.id,
            root_folder_id: rf_b.id,
            label: "4K".to_string(),
            folder_path: "Movie A (2024)".to_string(),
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
    for state in ["submitting", "queued", "downloading"] {
        let now = chrono::Utc::now().fixed_offset();
        let sib_id = t_a_sib.summary.id.as_i64();
        let td_id = rt
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    use marquee_db::entities::{download_clients, tracked_downloads};
                    use sea_orm::ActiveModelTrait;
                    let dc = download_clients::ActiveModel {
                        name: sea_orm::Set(format!("dc-{state}")),
                        client_type: sea_orm::Set("qbittorrent".to_string()),
                        protocol: sea_orm::Set("torrent".to_string()),
                        base_url: sea_orm::Set("http://127.0.0.1:8080".to_string()),
                        category_movies: sea_orm::Set("movies".to_string()),
                        category_tv: sea_orm::Set("tv".to_string()),
                        category_anime: sea_orm::Set("anime".to_string()),
                        enabled: sea_orm::Set(true),
                        priority: sea_orm::Set(1),
                        remove_completed: sea_orm::Set(false),
                        remove_failed: sea_orm::Set(false),
                        add_paused: sea_orm::Set(false),
                        ignore_tls_errors: sea_orm::Set(false),
                        options_json: sea_orm::Set("{}".to_string()),
                        created_at: sea_orm::Set(now),
                        updated_at: sea_orm::Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let td = tracked_downloads::ActiveModel {
                        client_id: sea_orm::Set(Some(dc.id)),
                        external_id: sea_orm::Set(Some(format!("ext-{state}"))),
                        protocol: sea_orm::Set("torrent".to_string()),
                        release_title: sea_orm::Set("Movie.A.2024".to_string()),
                        media_item_id: sea_orm::Set(Some(item_a.id.as_i64())),
                        version_target_id: sea_orm::Set(Some(sib_id)),
                        state: sea_orm::Set(state.to_string()),
                        retry_count: sea_orm::Set(0),
                        fallback_triggered: sea_orm::Set(false),
                        files_checked: sea_orm::Set(false),
                        grabbed_at: sea_orm::Set(now),
                        updated_at: sea_orm::Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>(td.id)
                })
            })
            .await
            .unwrap();
        let rep_err = rt
            .targets
            .move_target(
                MoveTargetRequest {
                    version_target_id: t_a.summary.id,
                    dest_library_id: lib_b.id,
                    dest_root_folder_id: rf_b.id,
                    dest_folder_path: None,
                    new_label: None,
                    new_edition: None,
                    new_tag_ids: None,
                    move_files: false,
                    collision_action: MoveCollisionAction::ReplaceExisting {
                        replace_target_id: t_a_sib.summary.id,
                    },
                    routing_mode: None,
                    routed_by_rule_id: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect_err("ReplaceExisting must block on active/queued download on replaced sibling");
        assert!(
            matches!(rep_err, CoreError::Conflict(_)),
            "expected Conflict for replaced state {state}, got {rep_err:?}"
        );
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    marquee_db::entities::tracked_downloads::Entity::delete_by_id(td_id)
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn replace_existing_preserves_import_list_provenance_and_syncs_request_library() {
    use marquee_db::entities::{import_list_managed_targets, import_lists, media_requests, users};
    use sea_orm::ActiveModelTrait;

    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "Provenance Film", "22001").await;

    let t_a = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "Provenance Film (2024)".to_string(),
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
    let t_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_b.id,
            root_folder_id: rf_b.id,
            label: "4K".to_string(),
            folder_path: "Provenance Film (2024)".to_string(),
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

    let (list_id, req_a_id) = rt
        .db
        .write_tx(|tx| {
            let now = chrono::Utc::now().fixed_offset();
            let t_a_id = t_a.summary.id.as_i64();
            let t_b_id = t_b.summary.id.as_i64();
            let lib_a_id = lib_a.id.as_i64();
            let item_id = item.id.as_i64();
            Box::pin(async move {
                let qp_id = marquee_db::entities::quality_profiles::Entity::find()
                    .one(tx)
                    .await?
                    .expect("bootstrapped quality profile")
                    .id;
                let user = users::ActiveModel {
                    id: sea_orm::Set(uuid::Uuid::new_v4().to_string()),
                    username: sea_orm::Set("prov-user".to_string()),
                    disabled: sea_orm::Set(false),
                    preferences_json: sea_orm::Set("{}".to_string()),
                    created_at: sea_orm::Set(now),
                    updated_at: sea_orm::Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let list = import_lists::ActiveModel {
                    name: sea_orm::Set("Prov List".to_string()),
                    provider: sea_orm::Set("tmdb".to_string()),
                    enabled: sea_orm::Set(true),
                    action: sea_orm::Set("add_to_library".to_string()),
                    media_filter: sea_orm::Set("movie".to_string()),
                    config_json: sea_orm::Set("{}".to_string()),
                    show_on_discover: sea_orm::Set(false),
                    discover_sort_order: sea_orm::Set(0),
                    target_library_id: sea_orm::Set(Some(lib_a_id)),
                    monitored: sea_orm::Set(true),
                    search_on_add: sea_orm::Set(false),
                    max_items_per_sync: sea_orm::Set(100),
                    sync_interval_minutes: sea_orm::Set(60),
                    shared_with_users: sea_orm::Set(false),
                    sync_level: sea_orm::Set("unmonitor".to_string()),
                    last_item_count: sea_orm::Set(0),
                    created_at: sea_orm::Set(now),
                    updated_at: sea_orm::Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_managed_targets::ActiveModel {
                    import_list_id: sea_orm::Set(list.id),
                    version_target_id: sea_orm::Set(t_b_id),
                    media_type: sea_orm::Set("movie".to_string()),
                    tmdb_id: sea_orm::Set(22001),
                    added_at: sea_orm::Set(now),
                }
                .insert(tx)
                .await?;
                let req_a = media_requests::ActiveModel {
                    user_id: sea_orm::Set(user.id),
                    media_type: sea_orm::Set("movie".to_string()),
                    tmdb_id: sea_orm::Set(22001),
                    title: sea_orm::Set("Provenance Film".to_string()),
                    quality_profile_id: sea_orm::Set(qp_id),
                    status: sea_orm::Set("processing".to_string()),
                    source: sea_orm::Set("manual".to_string()),
                    monitor_future_seasons: sea_orm::Set(false),
                    media_item_id: sea_orm::Set(Some(item_id)),
                    version_target_id: sea_orm::Set(Some(t_a_id)),
                    target_library_id: sea_orm::Set(Some(lib_a_id)),
                    created_at: sea_orm::Set(now),
                    updated_at: sea_orm::Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((list.id, req_a.id))
            })
        })
        .await
        .unwrap();

    rt.targets
        .move_target(
            MoveTargetRequest {
                version_target_id: t_a.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b.id,
                dest_folder_path: None,
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::ReplaceExisting {
                    replace_target_id: t_b.summary.id,
                },
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("ReplaceExisting succeeds");

    let prov = import_list_managed_targets::Entity::find_by_id((list_id, t_a.summary.id.as_i64()))
        .one(rt.db.read().conn())
        .await
        .unwrap();
    assert!(
        prov.is_some(),
        "import_list_managed_targets provenance must survive ReplaceExisting"
    );

    let req_after = media_requests::Entity::find_by_id(req_a_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        req_after.target_library_id,
        Some(lib_b.id.as_i64()),
        "cross-library move must update media_requests.target_library_id"
    );
}

#[tokio::test]
async fn relocation_chain_rename_updates_media_files_without_unique_collision() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "ChainFilm", "33001").await;

    let src_dir = std::path::PathBuf::from(&rf_a.path).join("ChainFilm (2024)");
    let dst_dir = std::path::PathBuf::from(&rf_b.path).join("ChainFilm (2024)");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    // Pre-existing file on disk triggers KeepBoth disambiguation `Movie.mkv -> Movie [4K].mkv`,
    // colliding with row 2's pre-move `relative_path` (`Movie [4K].mkv -> Movie [4K] [4K].mkv`).
    std::fs::write(dst_dir.join("Movie.mkv"), b"bystander").unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "4K".to_string(),
            folder_path: "ChainFilm (2024)".to_string(),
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
    // Scan `Movie.mkv` first so it deterministically receives the lower `media_files.id`
    // (preflight orders `owned_files` by `id ASC`).
    std::fs::write(src_dir.join("Movie.mkv"), b"file-1").unwrap();
    rt.scanner
        .scan_target(
            target.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    std::fs::write(src_dir.join("Movie [4K].mkv"), b"file-2").unwrap();
    rt.scanner
        .scan_target(
            target.summary.id,
            marquee_core::ScanOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let moved = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b.id,
                dest_folder_path: Some("ChainFilm (2024)".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::KeepBoth,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("chain rename relocation must succeed with 2-phase DB update");
    assert_eq!(moved.files_moved, 2);

    let after = rt.targets.get_target(target.summary.id).await.unwrap();
    let mut rels: Vec<String> = after.files.into_iter().map(|f| f.relative_path).collect();
    rels.sort();
    assert_eq!(rels, vec!["Movie [4K] [4K].mkv", "Movie [4K].mkv"]);
    assert_eq!(std::fs::read(dst_dir.join("Movie.mkv")).unwrap(), b"bystander");
}

#[tokio::test]
async fn pg_concurrent_relocation_root_folder_and_tag_locks() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let (iso_url, db_name) = marquee_db::create_isolated_postgres_test_db(&pg_url, "reloc_lk")
        .await
        .expect("create isolated pg db");
    let db = marquee_core::connect_migrate_and_bootstrap(&iso_url)
        .await
        .expect("connect and migrate pg");
    let rt = Arc::new(AppRuntime::new(
        db.clone(),
        Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let extra_rf_dir = dir.path().join("extra-rf");
    std::fs::create_dir_all(&extra_rf_dir).unwrap();
    let rf_b_extra = rt
        .libraries
        .add_root_folder(lib_b.id, &extra_rf_dir.to_string_lossy(), false)
        .await
        .unwrap();
    let tag = rt.tags.create("pg-reloc-tag").await.unwrap();
    let item = create_movie_item(&rt, "PgLockFilm", "44001").await;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "PgLockFilm (2024)".to_string(),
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

    let (mv_res, del_rf_res, del_tag_res) = tokio::join!(
        rt.targets.move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b_extra.id,
                dest_folder_path: Some("PgLockFilm (2024)".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: Some(vec![tag.id]),
                move_files: false,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: None,
            },
            CancellationToken::new(),
        ),
        rt.libraries.delete_root_folder(rf_b_extra.id),
        rt.tags.delete(tag.id),
    );
    let _ = (rf_b,);
    for label_err in [
        mv_res.err().map(|e| e.to_string()),
        del_rf_res.err().map(|e| e.to_string()),
        del_tag_res.err().map(|e| e.to_string()),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            !label_err.contains("40P01") && !label_err.to_ascii_lowercase().contains("deadlock"),
            "unexpected PostgreSQL deadlock: {label_err}"
        );
    }

    drop(rt);
    db.close_gracefully().await;
    marquee_db::drop_isolated_postgres_test_db(&pg_url, &db_name)
        .await
        .expect("drop isolated pg db");
}

#[tokio::test]
async fn relocation_utf8_label_and_system_auto_job_clears_deleted_rule() {
    let (dir, rt) = test_runtime().await;
    let rt = Arc::new(rt);
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "Cafe Film", "55001").await;

    // 40 UTF-8 chars (80 bytes): valid under VARCHAR(64), route, collision.rs, and validate_label.
    let utf8_label = "é".repeat(40);
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: utf8_label.clone(),
            folder_path: "Cafe Film (2024)".to_string(),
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

    // Enqueue a system auto-retag move (`created_by_user_id: None`, `routing_mode: None`)
    // referencing a deleted rule ID; TargetMoveJobHandler must clear it and succeed.
    let payload = serde_json::to_value(MoveTargetRequest {
        version_target_id: target.summary.id,
        dest_library_id: lib_b.id,
        dest_root_folder_id: rf_b.id,
        dest_folder_path: None,
        new_label: None,
        new_edition: None,
        new_tag_ids: None,
        move_files: false,
        collision_action: MoveCollisionAction::Fail,
        routing_mode: None,
        routed_by_rule_id: Some(Some(marquee_domain::RoutingRuleId::new(999_999))),
    })
    .unwrap();
    let enqueued = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: marquee_core::JOB_TARGET_MOVE.to_string(),
            queue_class: marquee_domain::QueueClass::DiskIo,
            dedup_key: Some(marquee_core::jobs::target_move_dedup_key(
                target.summary.id.as_i64(),
            )),
            priority: 0,
            payload,
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    let dispatched = rt.jobs.dispatch_due_once(&rt).await.unwrap();
    assert_eq!(dispatched, 1);
    for _ in 0..50 {
        let j = rt.jobs.get(enqueued.job_id).await.unwrap();
        if j.state == marquee_domain::JobState::Succeeded {
            break;
        }
        assert_ne!(
            j.state,
            marquee_domain::JobState::Failed,
            "system auto-retag move job failed: {:?}",
            j.error_message
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let after = rt.targets.get_target(target.summary.id).await.unwrap();
    assert_eq!(after.summary.library_id, lib_b.id);
    assert_eq!(after.summary.label, utf8_label);
    assert_eq!(after.summary.routed_by_rule_id, None);
}

fn make_simple_movie_profile_input(
    name: &str,
    media_type: marquee_domain::VirtualMediaType,
) -> marquee_core::SaveQualityProfileInput {
    marquee_core::SaveQualityProfileInput {
        language: "any".to_string(),
        name: name.to_string(),
        media_type,
        mode: marquee_domain::ProfileMode::Advanced,
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![marquee_domain::quality::QualityTierConfig {
            name: "Bluray-1080p".to_string(),
            allowed: true,
            min_mb_per_min: None,
            preferred_mb_per_min: None,
            max_mb_per_min: None,
            group: None,
        }],
        format_scores: std::collections::BTreeMap::new(),
        simple_config: None,
    }
}

#[tokio::test]
async fn library_delete_blocked_when_referenced_by_routing_rule() {
    let (dir, rt) = test_runtime().await;
    let (_lib_a, _rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let tag = rt.tags.create("rule-guard").await.unwrap();
    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Guard Lib B".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag.id],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let err = rt
        .libraries
        .delete(lib_b.id)
        .await
        .expect_err("library referenced by routing rule must fail delete");
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");

    rt.routing.delete_rule(rule.id).await.unwrap();
    rt.libraries.delete(lib_b.id).await.unwrap();
}

#[tokio::test]
async fn quality_profile_update_rejects_incompatible_media_type_for_routing_rule() {
    let (dir, rt) = test_runtime().await;
    let (_lib_a, _rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let prof = rt
        .quality
        .create_profile(make_simple_movie_profile_input(
            "Movie Rule Prof",
            marquee_domain::VirtualMediaType::Movie,
        ))
        .await
        .unwrap();
    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "Prof Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                quality_profile_ids: vec![prof.id],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let err = rt
        .quality
        .update_profile(
            prof.id,
            make_simple_movie_profile_input(
                "Movie Rule Prof",
                marquee_domain::VirtualMediaType::Series,
            ),
        )
        .await
        .expect_err("narrowing profile media_type incompatibly with routing rule must conflict");
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");

    // Widening to Any remains allowed.
    let updated = rt
        .quality
        .update_profile(
            prof.id,
            make_simple_movie_profile_input(
                "Movie Rule Prof",
                marquee_domain::VirtualMediaType::Any,
            ),
        )
        .await
        .unwrap();
    assert_eq!(updated.media_type, marquee_domain::VirtualMediaType::Any);
}

#[tokio::test]
async fn reorder_rules_rejects_empty_and_duplicate_ids() {
    let (dir, rt) = test_runtime().await;
    let (_lib_a, _rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let tag = rt.tags.create("reorder-tag").await.unwrap();
    let r1 = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Reorder 1".to_string(),
            priority: Some(15),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    assert!(matches!(
        rt.routing.reorder_rules(vec![]).await.unwrap_err(),
        CoreError::Validation { .. }
    ));
    assert!(matches!(
        rt.routing.reorder_rules(vec![r1.id, r1.id]).await.unwrap_err(),
        CoreError::Validation { .. }
    ));
    assert_eq!(rt.routing.get_rule(r1.id).await.unwrap().priority, 15);
}

#[tokio::test]
async fn pg_concurrent_delete_profile_move_target_and_create_rule() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let (iso_url, db_name) = marquee_db::create_isolated_postgres_test_db(&pg_url, "rout_prof")
        .await
        .expect("create isolated pg db");
    let db = marquee_core::connect_migrate_and_bootstrap(&iso_url)
        .await
        .expect("connect and migrate pg");
    let rt = Arc::new(AppRuntime::new(
        db.clone(),
        Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let prof = rt
        .quality
        .create_profile(make_simple_movie_profile_input(
            "PG Concurrent Prof",
            marquee_domain::VirtualMediaType::Movie,
        ))
        .await
        .unwrap();
    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "PG Sole Profile Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                quality_profile_ids: vec![prof.id],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();
    let item = create_movie_item(&rt, "PgProfFilm", "66001").await;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "PgProfFilm (2024)".to_string(),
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

    let (del_res, mv_res, cr_res) = tokio::join!(
        rt.quality.delete_profile(prof.id),
        rt.targets.move_target(
            MoveTargetRequest {
                version_target_id: target.summary.id,
                dest_library_id: lib_b.id,
                dest_root_folder_id: rf_b.id,
                dest_folder_path: Some("PgProfFilm (2024)".to_string()),
                new_label: None,
                new_edition: None,
                new_tag_ids: None,
                move_files: false,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: Some(Some(rule.id)),
            },
            CancellationToken::new(),
        ),
        rt.routing.create_rule(CreateRoutingRuleInput {
            name: "PG Race Rule".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                quality_profile_ids: vec![prof.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        }),
    );

    for err_str in [
        del_res.err().map(|e| e.to_string()),
        mv_res.err().map(|e| e.to_string()),
        cr_res.err().map(|e| e.to_string()),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            !err_str.contains("40P01") && !err_str.to_ascii_lowercase().contains("deadlock"),
            "unexpected PostgreSQL deadlock: {err_str}"
        );
    }

    // Invariant: zero enabled routing rules may remain with empty conditions.
    for r in rt.routing.list_rules().await.unwrap() {
        if r.enabled {
            assert!(
                !r.conditions.is_empty(),
                "enabled routing rule {} lost all conditions after concurrent profile delete",
                r.id
            );
        }
    }

    drop(rt);
    db.close_gracefully().await;
    marquee_db::drop_isolated_postgres_test_db(&pg_url, &db_name)
        .await
        .expect("drop isolated pg db");
}

#[tokio::test]
async fn pg_concurrent_delete_rule_and_update_target_lock_order() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let (iso_url, db_name) = marquee_db::create_isolated_postgres_test_db(&pg_url, "rout_del")
        .await
        .expect("create isolated pg db");
    let db = marquee_core::connect_migrate_and_bootstrap(&iso_url)
        .await
        .expect("connect and migrate pg");
    let rt = Arc::new(AppRuntime::new(
        db.clone(),
        Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let tag = rt.tags.create("pg-del-rule-tag").await.unwrap();
    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "PG Delete Lock Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();
    let item = create_movie_item(&rt, "PgDelRuleFilm", "66002").await;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "PgDelRuleFilm (2024)".to_string(),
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

    let (del_res, upd_res) = tokio::join!(
        rt.routing.delete_rule(rule.id),
        rt.targets.update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                routed_by_rule_id: Some(Some(rule.id)),
                ..Default::default()
            },
        ),
    );
    for err_str in [
        del_res.err().map(|e| e.to_string()),
        upd_res.err().map(|e| e.to_string()),
    ]
    .into_iter()
    .flatten()
    {
        assert!(
            !err_str.contains("40P01") && !err_str.to_ascii_lowercase().contains("deadlock"),
            "unexpected PostgreSQL deadlock: {err_str}"
        );
    }

    drop(rt);
    db.close_gracefully().await;
    marquee_db::drop_isolated_postgres_test_db(&pg_url, &db_name)
        .await
        .expect("drop isolated pg db");
}

#[tokio::test]
async fn update_target_unchanged_fields_and_suppress_auto_move_skip_auto_move() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let tag_auto = rt.tags.create("auto-move-guard").await.unwrap();
    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "Auto Guard".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_b.id,
            target_root_folder_id: rf_b.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag_auto.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: true,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let item = create_movie_item(&rt, "NoMove Film", "77001").await;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "NoMove Film (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_auto.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Echoing unchanged tag_ids while toggling monitored must NOT trigger auto-move.
    let unchanged = rt
        .targets
        .update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                monitored: Some(false),
                tag_ids: Some(vec![tag_auto.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        unchanged
            .routing_suggestion
            .as_ref()
            .is_none_or(|s| s.auto_move_job_id.is_none()),
        "echoing unchanged tag_ids must not enqueue an auto-move job"
    );

    // Changing tag_ids WITH suppress_auto_move=true returns suggestion without enqueueing job.
    let target2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p Alt".to_string(),
            folder_path: "NoMove Film Alt (2024)".to_string(),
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
    let suppressed = rt
        .targets
        .update_target(
            target2.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_auto.id]),
                suppress_auto_move: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        suppressed
            .routing_suggestion
            .as_ref()
            .is_some_and(|s| s.auto_move_job_id.is_none()),
        "suppress_auto_move must not enqueue a target_move job"
    );
}

#[tokio::test]
async fn same_library_root_folder_move_excludes_self_from_siblings_and_preview() {
    let (dir, rt) = test_runtime().await;
    let (lib_a, rf_a, _lib_b, _rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let rf_a2_dir = dir.path().join("movies-rf2");
    std::fs::create_dir_all(&rf_a2_dir).unwrap();
    let rf_a2 = rt
        .libraries
        .add_root_folder(lib_a.id, &rf_a2_dir.to_string_lossy(), false)
        .await
        .unwrap();
    let tag = rt.tags.create("same-lib-rf").await.unwrap();
    rt.routing
        .create_rule(CreateRoutingRuleInput {
            name: "Same Lib RF2".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: lib_a.id,
            target_root_folder_id: rf_a2.id,
            default_label: None,
            conditions: RoutingConditions {
                tag_ids: vec![tag.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();
    let item = create_movie_item(&rt, "SameLib Film", "77002").await;
    let t1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "SameLib Film (2024)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    let t2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a2.id,
            label: "4K".to_string(),
            folder_path: "SameLib Film (2024)".to_string(),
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

    let eval_out = rt
        .routing
        .evaluate_for_context(marquee_core::EvaluateRoutingInput {
            stage: marquee_domain::RoutingStage::Reconcile,
            media_type: MediaType::Movie,
            media_item_id: Some(item.id),
            moving_target_id: Some(t1.summary.id),
            tag_ids: vec![tag.id],
            genre_ids: vec![],
            quality_profile_id: None,
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: None,
            original_language: None,
            edition: None,
            proposed_folder_path: Some("SameLib Film (2024)".to_string()),
            proposed_label: Some("1080p".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(eval_out.existing_siblings.len(), 1);
    assert_eq!(eval_out.existing_siblings[0].version_target_id, t2.summary.id);

    let previews = rt
        .routing
        .preview_reconcile(marquee_core::ReconcilePreviewFilter::default())
        .await
        .unwrap();
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].existing_siblings.len(), 1);
    assert_eq!(previews[0].existing_siblings[0].version_target_id, t2.summary.id);
}

#[tokio::test]
async fn reconcile_job_enforces_safe_mode_fails_all_error_and_skips_completed() {
    let (dir, rt) = test_runtime().await;
    let rt = Arc::new(rt);
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "ReconcileJob Film", "77003").await;
    let t1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "ReconcileJob Film (2024)".to_string(),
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

    // 1. Toggle read_only_mode on: 0-file disk-touching item must fail and mark job Failed.
    let mut mm = rt.importer.get_media_management_config().await.unwrap();
    mm.read_only_mode = true;
    rt.importer.update_media_management_config(mm.clone()).await.unwrap();

    let payload = serde_json::json!({
        "items": [{
            "version_target_id": t1.summary.id,
            "dest_library_id": lib_b.id,
            "dest_root_folder_id": rf_b.id,
            "collision_action": { "action": "fail" },
            "move_files": true
        }]
    });
    let job1 = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: marquee_core::JOB_ROUTING_RECONCILE_APPLY.to_string(),
            queue_class: marquee_domain::QueueClass::DiskIo,
            dedup_key: Some("test-reconcile-ro".to_string()),
            priority: 10,
            payload,
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    for _ in 0..50 {
        let j = rt.jobs.get(job1.job_id).await.unwrap();
        if j.state == marquee_domain::JobState::Failed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        rt.jobs.get(job1.job_id).await.unwrap().state,
        marquee_domain::JobState::Failed
    );
    assert_eq!(rt.targets.get_target(t1.summary.id).await.unwrap().summary.library_id, lib_a.id);

    // 2. completed_target_ids skips already-completed targets on resume.
    mm.read_only_mode = false;
    rt.importer.update_media_management_config(mm.clone()).await.unwrap();
    let payload_resume = serde_json::json!({
        "items": [{
            "version_target_id": t1.summary.id,
            "dest_library_id": lib_b.id,
            "dest_root_folder_id": rf_b.id,
            "collision_action": { "action": "fail" },
            "move_files": false
        }],
        "completed_target_ids": [t1.summary.id.as_i64()]
    });
    let job2 = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: marquee_core::JOB_ROUTING_RECONCILE_APPLY.to_string(),
            queue_class: marquee_domain::QueueClass::DiskIo,
            dedup_key: Some("test-reconcile-resume".to_string()),
            priority: 10,
            payload: payload_resume,
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    for _ in 0..50 {
        let j = rt.jobs.get(job2.job_id).await.unwrap();
        if j.state == marquee_domain::JobState::Succeeded {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        rt.jobs.get(job2.job_id).await.unwrap().state,
        marquee_domain::JobState::Succeeded
    );
    assert_eq!(
        rt.targets.get_target(t1.summary.id).await.unwrap().summary.library_id,
        lib_a.id,
        "completed_target_ids must skip moving t1 on resume"
    );
}

#[tokio::test]
async fn system_auto_retag_move_skips_target_pinned_while_queued() {
    let (dir, rt) = test_runtime().await;
    let rt = Arc::new(rt);
    let (lib_a, rf_a, lib_b, rf_b) = setup_two_movie_libraries(&rt, &dir).await;
    let item = create_movie_item(&rt, "PinnedQueue Film", "77004").await;
    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib_a.id,
            root_folder_id: rf_a.id,
            label: "1080p".to_string(),
            folder_path: "PinnedQueue Film (2024)".to_string(),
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

    let payload = serde_json::to_value(MoveTargetRequest {
        version_target_id: target.summary.id,
        dest_library_id: lib_b.id,
        dest_root_folder_id: rf_b.id,
        dest_folder_path: None,
        new_label: None,
        new_edition: None,
        new_tag_ids: None,
        move_files: false,
        collision_action: MoveCollisionAction::Fail,
        routing_mode: None,
        routed_by_rule_id: None,
    })
    .unwrap();
    let enqueued = rt
        .jobs
        .enqueue(marquee_core::EnqueueJobRequest {
            kind: marquee_core::JOB_TARGET_MOVE.to_string(),
            queue_class: marquee_domain::QueueClass::DiskIo,
            dedup_key: Some(marquee_core::jobs::target_move_dedup_key(
                target.summary.id.as_i64(),
            )),
            priority: 0,
            payload,
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    // User pins target before worker executes the system auto-retag move job.
    rt.targets
        .update_target(
            target.summary.id,
            UpdateVersionTargetInput {
                routing_mode: Some(RoutingMode::Pinned),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    for _ in 0..50 {
        let j = rt.jobs.get(enqueued.job_id).await.unwrap();
        if j.state == marquee_domain::JobState::Succeeded {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        rt.targets.get_target(target.summary.id).await.unwrap().summary.library_id,
        lib_a.id,
        "system auto-retag job must skip target pinned while queued"
    );
}





