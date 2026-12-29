//! Series multi-version routing, retag, and reconcile permutation tests.
//!
//! Exercises TV show cross-library versions, season/flat layouts, sidecar relocation,
//! Add-stage routing, retag auto-move vs suggestion, and reconcile moves.

use super::*;

/// Tests TV show multi-versioning across libraries, season-folder vs flat layouts,
/// sidecar import/relocation, Add-stage routing, mid-season non-relocation invariant,
/// retag suggestion vs auto-move, pinned exclusion, and reconcile + move_target.
#[tokio::test]
async fn series_multi_version_routing_retag_and_reconcile_permutations() {
    let (dir, rt) = test_runtime("series_multi_version_routing.sqlite", false).await;
    let (_, _, tv_1080_prof, tv_4k_prof) = create_profiles(&rt).await;

    let (tv_std, tv_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "TV Shows",
        "tv-std",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;
    let (tv_4k, tv_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K TV Shows",
        "tv-4k",
        MediaType::Series,
        Some(tv_4k_prof),
        true,
    )
    .await;
    let (tv_kids, tv_kids_rf) = create_library_with_root(
        &rt,
        &dir,
        "Kids TV",
        "tv-kids",
        MediaType::Series,
        Some(tv_1080_prof),
        true,
    )
    .await;

    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();

    let tag_4k_suggest = rt.tags.create("tv-4k-suggest").await.unwrap();
    let tag_4k_auto = rt.tags.create("tv-4k-auto").await.unwrap();

    let r_kids = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Kids TV".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_kids.id,
            target_root_folder_id: tv_kids_rf.id,
            default_label: Some("Kids".to_string()),
            conditions: RoutingConditions {
                content_ratings: vec!["TV-Y".to_string(), "TV-G".to_string()],
                ..Default::default()
            },
            relocate_on_import: true, // Series should still NOT relocate mid-season on import
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let r_suggest = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "TV 4K Suggest".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_4k.id,
            target_root_folder_id: tv_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k_suggest.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let r_auto = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "TV 4K Auto".to_string(),
            priority: Some(30),
            enabled: true,
            media_type: MediaType::Series,
            target_library_id: tv_4k.id,
            target_root_folder_id: tv_4k_rf.id,
            default_label: Some("4K".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_4k_auto.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: true,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // 1. Add-stage evaluation matches Kids TV for TV-Y rating.
    let add_eval = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Add,
            media_type: MediaType::Series,
            media_item_id: None,
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![],
            quality_profile_id: Some(tv_1080_prof),
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: Some("TV-Y".to_string()),
            original_language: Some("en".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(add_eval.evaluation.matched_rule_id, Some(r_kids.id));
    assert_eq!(add_eval.evaluation.target_library_id, Some(tv_kids.id));

    // 2. Create a series with 2 episodes and 3 version targets:
    //    - vt_std:  TV Shows (season folders ON, Auto, TV-Y so Kids rule matches in Reconcile)
    //    - vt_4k:   4K TV Shows (season folders ON)
    //    - vt_flat: TV Shows (season folders OFF, Pinned)
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Bluey".to_string(),
            year: Some(2018),
            overview: None,
            status: Some("Continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(7),
            content_rating: Some("TV-Y".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("ABC Kids".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "82728".to_string())],
            aliases: vec![],
            genres: vec!["Family".to_string()],
            synced_now: false,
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
                air_date: Some("2018-10-01".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Magic Xylophone".to_string()),
                        overview: None,
                        air_date: Some("2018-10-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(7),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Hospital".to_string()),
                        overview: None,
                        air_date: Some("2018-10-02".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(7),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let eps = list_show_episodes(&rt, show.id).await;
    assert_eq!(eps.len(), 2);

    let vt_std = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "1080p".to_string(),
            folder_path: "Bluey (2018)".to_string(),
            quality_profile_id: Some(tv_1080_prof),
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

    let vt_4k = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_4k.id,
            root_folder_id: tv_4k_rf.id,
            label: "4K".to_string(),
            folder_path: "Bluey (2018)".to_string(),
            quality_profile_id: Some(tv_4k_prof),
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

    let vt_flat = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "720p Flat".to_string(),
            folder_path: "Bluey (2018) [720p]".to_string(),
            quality_profile_id: Some(tv_1080_prof),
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
        .update_target(
            vt_flat.summary.id,
            UpdateVersionTargetInput {
                routing_mode: Some(RoutingMode::Pinned),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 3. Import E01 + .srt sidecar into vt_std -> must NOT relocate mid-season even though
    //    r_kids has relocate_on_import = true and matches TV-Y.
    let s1e1_std = dl_dir.join("Bluey.S01E01.1080p.WEB-DL.x264-GRP.mkv");
    let s1e1_srt = dl_dir.join("Bluey.S01E01.1080p.WEB-DL.x264-GRP.en.srt");
    std::fs::write(&s1e1_std, b"bluey-s01e01-1080p").unwrap();
    std::fs::write(&s1e1_srt, b"1\n00:00:01,000 --> 00:00:02,000\nHi!\n").unwrap();

    let imp_std = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s1e1_std,
            version_target_id: vt_std.summary.id,
            episode_ids: vec![eps[0].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert_eq!(
        rt.targets.get_target(vt_std.summary.id).await.unwrap().summary.library_id,
        tv_std.id,
        "series import must never relocate mid-season"
    );
    assert!(
        imp_std.relative_path.contains("Season"),
        "expected season folder in relative_path: {}",
        imp_std.relative_path
    );

    // 4. Import multi-episode S01E01E02 into vt_4k and S01E01 into vt_flat (no season folder).
    let s1_4k = dl_dir.join("Bluey.S01E01E02.2160p.WEB-DL.HDR10.x265-GRP.mkv");
    std::fs::write(&s1_4k, b"bluey-s01e01e02-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: s1_4k,
            version_target_id: vt_4k.summary.id,
            episode_ids: vec![eps[0].0, eps[1].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();

    let s1_flat = dl_dir.join("Bluey.S01E01.720p.WEB-DL.x264-GRP.mkv");
    std::fs::write(&s1_flat, b"bluey-s01e01-720p").unwrap();
    let imp_flat = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s1_flat,
            version_target_id: vt_flat.summary.id,
            episode_ids: vec![eps[0].0],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: None,
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .unwrap();
    assert!(
        !imp_flat.relative_path.contains("Season"),
        "flat target must not create season folders: {}",
        imp_flat.relative_path
    );

    // Verify independent rollups per version target.
    let d_std = rt.targets.get_target(vt_std.summary.id).await.unwrap();
    let d_4k = rt.targets.get_target(vt_4k.summary.id).await.unwrap();
    let d_flat = rt.targets.get_target(vt_flat.summary.id).await.unwrap();
    assert_eq!(d_std.summary.available_episode_count, 1);
    assert_eq!(d_4k.summary.available_episode_count, 2);
    assert_eq!(d_flat.summary.available_episode_count, 1);

    // 5. Reconcile preview detects vt_std (and vt_4k) drifted from Kids TV, while skipping pinned vt_flat.
    let preview = rt
        .routing
        .preview_reconcile(ReconcilePreviewFilter {
            library_id: None,
            media_type: Some(MediaType::Series),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(preview.iter().any(|p| p.version_target_id == vt_std.summary.id));
    assert!(
        !preview.iter().any(|p| p.version_target_id == vt_flat.summary.id),
        "pinned series target must not appear in reconcile preview"
    );

    // 6. Disable r_kids so tag-based retag rules can be exercised on vt_std.
    rt.routing
        .update_rule(
            r_kids.id,
            marquee_core::UpdateRoutingRuleInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Retag with suggestion-only tag -> returns suggestion with CollisionLevel::LibrarySibling (vt_4k is in tv_4k).
    let sug_res = rt
        .targets
        .update_target(
            vt_std.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_4k_suggest.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sug = sug_res.routing_suggestion.expect("expected suggestion");
    assert_eq!(sug.matched_rule_id, r_suggest.id);
    assert_eq!(sug.dest_library_id, tv_4k.id);
    assert_ne!(sug.collision_level, CollisionLevel::None);
    assert!(sug.auto_move_job_id.is_none());

    // Retag a fresh non-colliding show with auto_move_on_retag = true -> enqueues move job.
    let show2 = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("Continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: Some("TV-MA".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    let vt_sev = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show2.id,
            library_id: tv_std.id,
            root_folder_id: tv_std_rf.id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: Some(tv_1080_prof),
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
    let auto_res = rt
        .targets
        .update_target(
            vt_sev.summary.id,
            UpdateVersionTargetInput {
                tag_ids: Some(vec![tag_4k_auto.id]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let auto_sug = auto_res.routing_suggestion.expect("expected auto suggestion");
    assert_eq!(auto_sug.matched_rule_id, r_auto.id);
    assert!(auto_sug.auto_move_job_id.is_some());

    // 7. Execute cross-library move_target on vt_std -> Kids TV and verify episode file moves.
    let moved = rt
        .targets
        .move_target(
            MoveTargetRequest {
                version_target_id: vt_std.summary.id,
                dest_library_id: tv_kids.id,
                dest_root_folder_id: tv_kids_rf.id,
                dest_folder_path: None,
                new_label: Some("Kids".to_string()),
                new_edition: None,
                new_tag_ids: None,
                move_files: true,
                collision_action: MoveCollisionAction::Fail,
                routing_mode: None,
                routed_by_rule_id: Some(Some(r_kids.id)),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(moved.new_library_id, tv_kids.id);
    assert_eq!(moved.files_moved, 1);

    let moved_detail = rt.targets.get_target(vt_std.summary.id).await.unwrap();
    assert!(
        Path::new(&tv_kids_rf.path)
            .join(&moved_detail.summary.folder_path)
            .join(&moved_detail.files[0].relative_path)
            .exists()
    );

    let conn = rt.db.read().conn();
    let reloc_events = activity_history::Entity::find()
        .filter(activity_history::Column::VersionTargetId.eq(vt_std.summary.id.as_i64()))
        .filter(activity_history::Column::EventType.eq("relocated"))
        .count(conn)
        .await
        .unwrap();
    assert_eq!(reloc_events, 1);
    assert_eq!(
        media_files::Entity::find()
            .filter(media_files::Column::VersionTargetId.eq(vt_std.summary.id.as_i64()))
            .count(conn)
            .await
            .unwrap(),
        1
    );
}
