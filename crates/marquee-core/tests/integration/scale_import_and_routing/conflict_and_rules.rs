//! Import conflict policies, version folder layouts, and routing rule condition permutations.
//!
//! Exercises `ImportConflictPolicy`, `VersionFolderLayout`, and multi-rule priority/upgrade
//! matching using shared fixtures from `super`.

use super::*;

/// Tests all three `ImportConflictPolicy` variants (`WarnKeepCurrent`,
/// `KeepBothDisambiguate`, `ReplaceExisting`) across `SharedFolder` and
/// `SeparateFolders` version layouts, including the 2+ sibling guard on `ReplaceExisting`.
#[tokio::test]
async fn multi_library_conflict_policies_and_folder_layout_permutations() {
    let (dir, rt) = test_runtime("routing_conflict_policies.sqlite", false).await;
    let (movie_all_prof, _, _, _) = create_profiles(&rt).await;
    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_4k, mov_4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K Movies",
        "movies-4k",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let recycle_dir = dir.path().join("recycle");
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&recycle_dir).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();

    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K HDR -> 4K Movies".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_4k.id,
            target_root_folder_id: mov_4k_rf.id,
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

    // Helper to create a movie with an existing sibling in 4K Movies and an incoming
    // target in Standard Movies.
    let setup_pair = |title: &'static str, tmdb: &'static str, year: i32| {
        let rt = rt.clone();
        let mov_std_id = mov_std.id;
        let mov_std_rf_id = mov_std_rf.id;
        let mov_4k_id = mov_4k.id;
        let mov_4k_rf_id = mov_4k_rf.id;
        let dl_dir = dl_dir.clone();
        async move {
            let item = rt
                .catalog
                .upsert_movie(UpsertMovieInput {
                    title: title.to_string(),
                    year: Some(year),
                    overview: None,
                    status: Some("Released".to_string()),
                    poster_url: None,
                    backdrop_url: None,
                    runtime_mins: Some(130),
                    content_rating: Some("PG-13".to_string()),
                    original_language: Some("en".to_string()),
                    collection_id: None,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    external_ids: vec![(ExternalIdProvider::TmdbMovie, tmdb.to_string())],
                    aliases: vec![],
                    genres: vec![],
                    synced_now: false,
                })
                .await
                .unwrap();

            let folder = format!("{title} ({year})");
            let existing_4k = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: item.id,
                    library_id: mov_4k_id,
                    root_folder_id: mov_4k_rf_id,
                    label: "4K".to_string(),
                    folder_path: folder.clone(),
                    quality_profile_id: Some(movie_all_prof),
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

            let seed_src = dl_dir.join(format!(
                "{}.{}.2160p.WEB-DL.HDR10.x265-OLD.mkv",
                title.replace(' ', "."),
                year
            ));
            std::fs::write(&seed_src, b"existing-4k-sibling").unwrap();
            rt.importer
                .import_file(ImportFileRequest {
                    source_path: seed_src,
                    version_target_id: existing_4k.summary.id,
                    episode_ids: vec![],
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

            let incoming = rt
                .targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: item.id,
                    library_id: mov_std_id,
                    root_folder_id: mov_std_rf_id,
                    label: "Default".to_string(),
                    folder_path: folder,
                    quality_profile_id: Some(movie_all_prof),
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

            (item, existing_4k.summary.id, incoming.summary.id)
        }
    };

    // 1. WarnKeepCurrent: keeps incoming in Standard Movies, leaves 4K sibling untouched.
    let (_m1, sib1, inc1) = setup_pair("Tenet", "577922", 2020).await;
    let src1 = dl_dir.join("Tenet.2020.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src1, b"incoming-tenet-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src1,
            version_target_id: inc1,
            episode_ids: vec![],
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

    let inc1_after = rt.targets.get_target(inc1).await.unwrap();
    let sib1_after = rt.targets.get_target(sib1).await.unwrap();
    assert_eq!(inc1_after.summary.library_id, mov_std.id);
    assert_eq!(sib1_after.summary.library_id, mov_4k.id);
    assert_eq!(inc1_after.files.len(), 1);
    assert_eq!(sib1_after.files.len(), 1);

    // 2. KeepBothDisambiguate under SharedFolder.
    rt.routing
        .update_rule(
            rule.id,
            marquee_core::UpdateRoutingRuleInput {
                import_conflict_policy: Some(ImportConflictPolicy::KeepBothDisambiguate),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    rt.routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SharedFolder,
            default_label_from_library: true,
        })
        .await
        .unwrap();

    let (_m2, sib2, inc2) = setup_pair("Inception", "27205", 2010).await;
    let src2 = dl_dir.join("Inception.2010.2160p.Remux.DV.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src2, b"incoming-inception-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src2,
            version_target_id: inc2,
            episode_ids: vec![],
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

    let inc2_after = rt.targets.get_target(inc2).await.unwrap();
    let sib2_after = rt.targets.get_target(sib2).await.unwrap();
    assert_eq!(inc2_after.summary.library_id, mov_4k.id);
    assert_ne!(
        inc2_after.summary.label, sib2_after.summary.label,
        "KeepBothDisambiguate must disambiguate label"
    );
    assert_eq!(
        inc2_after.summary.folder_path, sib2_after.summary.folder_path,
        "SharedFolder layout keeps same folder"
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&sib2_after.summary.folder_path)
            .join(&sib2_after.files[0].relative_path)
            .exists()
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&inc2_after.summary.folder_path)
            .join(&inc2_after.files[0].relative_path)
            .exists()
    );

    // 3. KeepBothDisambiguate under SeparateFolders.
    rt.routing
        .update_settings(VersionsSettings {
            folder_layout: VersionFolderLayout::SeparateFolders,
            default_label_from_library: true,
        })
        .await
        .unwrap();

    let (_m3, sib3, inc3) = setup_pair("Memento", "77", 2000).await;
    let src3 = dl_dir.join("Memento.2000.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src3, b"incoming-memento-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src3,
            version_target_id: inc3,
            episode_ids: vec![],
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

    let inc3_after = rt.targets.get_target(inc3).await.unwrap();
    let sib3_after = rt.targets.get_target(sib3).await.unwrap();
    assert_eq!(inc3_after.summary.library_id, mov_4k.id);
    assert_ne!(
        inc3_after.summary.folder_path, sib3_after.summary.folder_path,
        "SeparateFolders layout must assign a distinct folder path"
    );
    assert!(
        Path::new(&mov_4k_rf.path)
            .join(&inc3_after.summary.folder_path)
            .join(&inc3_after.files[0].relative_path)
            .exists()
    );

    // 4. ReplaceExisting with 1 sibling -> atomically replaces sibling & recycles its file.
    rt.routing
        .update_rule(
            rule.id,
            marquee_core::UpdateRoutingRuleInput {
                import_conflict_policy: Some(ImportConflictPolicy::ReplaceExisting),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (_m4, sib4, inc4) = setup_pair("Dunkirk", "374720", 2017).await;
    let sib4_before = rt.targets.get_target(sib4).await.unwrap();
    let old_sib4_disk = Path::new(&mov_4k_rf.path)
        .join(&sib4_before.summary.folder_path)
        .join(&sib4_before.files[0].relative_path);
    assert!(old_sib4_disk.exists());

    let src4 = dl_dir.join("Dunkirk.2017.2160p.Remux.HDR10.HEVC-UPGRADE.mkv");
    std::fs::write(&src4, b"incoming-dunkirk-remux").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src4,
            version_target_id: inc4,
            episode_ids: vec![],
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

    let inc4_after = rt.targets.get_target(inc4).await.unwrap();
    assert_eq!(inc4_after.summary.library_id, mov_4k.id);
    assert!(
        rt.targets.get_target(sib4).await.is_err(),
        "replaced sibling target must be deleted"
    );
    assert!(
        !old_sib4_disk.exists(),
        "replaced sibling file should be recycled off library disk"
    );

    // 5. ReplaceExisting with 2+ siblings -> safely refuses to guess and keeps current library.
    let (m5, sib5_a, inc5) = setup_pair("Prestige", "1124", 2006).await;
    let _sib5_b = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: m5.id,
            library_id: mov_4k.id,
            root_folder_id: mov_4k_rf.id,
            label: "4K IMAX".to_string(),
            folder_path: "Prestige (2006) [IMAX]".to_string(),
            quality_profile_id: Some(movie_all_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("IMAX".to_string()),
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

    let src5 = dl_dir.join("Prestige.2006.2160p.Remux.HDR10.HEVC-NEW.mkv");
    std::fs::write(&src5, b"incoming-prestige-4k").unwrap();
    rt.importer
        .import_file(ImportFileRequest {
            source_path: src5,
            version_target_id: inc5,
            episode_ids: vec![],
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

    let inc5_after = rt.targets.get_target(inc5).await.unwrap();
    assert_eq!(
        inc5_after.summary.library_id, mov_std.id,
        "ReplaceExisting must keep current library when 2+ siblings exist"
    );
    assert!(rt.targets.get_target(sib5_a).await.is_ok());
}

/// Tests routing rule condition matrix (priority, disabled fallthrough, reorder,
/// HDR modes & specific formats, edition regex, compound AND), upgrade + single-hop
/// relocation with recycle bin, and same-library multi-version upgrade isolation.
#[tokio::test]
async fn routing_rule_condition_matrix_and_upgrade_permutations() {
    let (dir, rt) = test_runtime("routing_condition_matrix.sqlite", false).await;
    let (movie_all_prof, movie_1080_prof, _, _) = create_profiles(&rt).await;

    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_dv, mov_dv_rf) = create_library_with_root(
        &rt,
        &dir,
        "Dolby Vision 4K",
        "movies-dv",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_sdr4k, mov_sdr4k_rf) = create_library_with_root(
        &rt,
        &dir,
        "4K SDR",
        "movies-sdr4k",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_vip, mov_vip_rf) = create_library_with_root(
        &rt,
        &dir,
        "VIP French",
        "movies-vip",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let recycle_dir = dir.path().join("recycle");
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&recycle_dir).unwrap();
    std::fs::create_dir_all(&dl_dir).unwrap();
    let mut cfg = rt.importer.get_media_management_config().await.unwrap();
    cfg.recycle_bin_path = Some(recycle_dir.to_string_lossy().to_string());
    rt.importer.update_media_management_config(cfg).await.unwrap();

    let tag_vip = rt.tags.create("vip").await.unwrap();

    // Seed a French Drama movie so "Drama" genre exists.
    let amelie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Amelie".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(122),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "194".to_string())],
            aliases: vec![],
            genres: vec!["Drama".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    let drama_genre = genre_id_by_name(&rt, "Drama").await;

    // Rule P10: Compound AND (tag=vip AND genre=Drama AND lang=fr AND profile=movie_all_prof).
    let r_vip = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "VIP French Drama".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_vip.id,
            target_root_folder_id: mov_vip_rf.id,
            default_label: Some("VIP".to_string()),
            conditions: RoutingConditions {
                tag_ids: vec![tag_vip.id],
                genre_ids: vec![drama_genre],
                quality_profile_ids: vec![movie_all_prof],
                original_languages: vec!["fr".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Rule P20: Specific HDR format (Dolby Vision only) + 2160p.
    let r_dv = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Dolby Vision 4K".to_string(),
            priority: Some(20),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_dv.id,
            target_root_folder_id: mov_dv_rf.id,
            default_label: Some("DV".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::HdrOnly,
                hdr_formats: vec!["DV".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // Rule P30: 4K SDR only (HdrMatchMode::SdrOnly).
    let r_sdr4k = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "4K SDR Only".to_string(),
            priority: Some(30),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_sdr4k.id,
            target_root_folder_id: mov_sdr4k_rf.id,
            default_label: Some("4K SDR".to_string()),
            conditions: RoutingConditions {
                resolutions: vec!["2160p".to_string()],
                hdr_mode: HdrMatchMode::SdrOnly,
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    // A. Compound AND: missing tag_vip fails P10 and falls through to P30 (4K SDR).
    let eval_missing_tag = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: None,
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_missing_tag.evaluation.matched_rule_id, Some(r_sdr4k.id));
    assert!(
        eval_missing_tag.evaluation.trace[0]
            .failed_conditions
            .contains(&"tag_ids".to_string())
    );

    // B. With tag_vip present, P10 wins over P20 (DV) and P30 (SDR).
    let eval_all_present = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![tag_vip.id],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("DV HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_all_present.evaluation.matched_rule_id, Some(r_vip.id));

    // C. Disabling P10 causes fallthrough to P20 (Dolby Vision).
    rt.routing
        .update_rule(
            r_vip.id,
            marquee_core::UpdateRoutingRuleInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let eval_disabled = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![tag_vip.id],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("DV HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_disabled.evaluation.matched_rule_id, Some(r_dv.id));
    assert_eq!(
        eval_disabled.evaluation.trace[0].skipped_reason.as_deref(),
        Some("disabled")
    );

    // D. Plain HDR10 (without DV) matches NEITHER P20 (DV) NOR P30 (SdrOnly).
    let eval_hdr10_only = rt
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Import,
            media_type: MediaType::Movie,
            media_item_id: Some(amelie.id),
            moving_target_id: None,
            tag_ids: vec![],
            genre_ids: vec![drama_genre],
            quality_profile_id: Some(movie_all_prof),
            has_file: true,
            file_resolution: Some("2160p".to_string()),
            file_hdr_format: Some("HDR10".to_string()),
            content_rating: Some("R".to_string()),
            original_language: Some("fr".to_string()),
            edition: None,
            proposed_folder_path: None,
            proposed_label: None,
        })
        .await
        .unwrap();
    assert_eq!(eval_hdr10_only.evaluation.matched_rule_id, None);

    // E. Upgrade + single-hop relocation: start with 1080p in Standard Movies, then upgrade
    //    to 2160p DV HDR10 -> old 1080p file recycled, target relocated to Dolby Vision 4K,
    //    dual outbox events emitted.
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: amelie.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Default".to_string(),
            folder_path: "Amelie (2001)".to_string(),
            quality_profile_id: Some(movie_all_prof),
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

    let src_1080 = dl_dir.join("Amelie.2001.1080p.WEB-DL.x264-GRP.mkv");
    std::fs::write(&src_1080, b"amelie-1080p").unwrap();
    let res_1080 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_1080,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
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
    assert!(!res_1080.is_upgrade);
    assert_eq!(
        rt.targets.get_target(vt.summary.id).await.unwrap().summary.library_id,
        mov_std.id
    );
    let old_1080_disk = res_1080.destination_path.clone();
    assert!(old_1080_disk.exists());

    // Upgrade to 2160p DV HDR10.
    let src_dv = dl_dir.join("Amelie.2001.2160p.Remux.DV.HDR10.HEVC-GRP.mkv");
    std::fs::write(&src_dv, b"amelie-2160p-dv").unwrap();
    let res_dv = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: src_dv,
            version_target_id: vt.summary.id,
            episode_ids: vec![],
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
    assert!(res_dv.is_upgrade);
    assert_eq!(res_dv.replaced_files.len(), 1);
    assert!(!old_1080_disk.exists(), "upgraded 1080p file must be retired");
    assert!(res_dv.destination_path.exists());

    let vt_after = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert_eq!(vt_after.summary.library_id, mov_dv.id);
    assert_eq!(vt_after.summary.routed_by_rule_id, Some(r_dv.id));

    let conn = rt.db.read().conn();
    let refreshes = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH))
        .all(conn)
        .await
        .unwrap();
    assert!(
        refreshes.len() >= 3,
        "expected initial import + old-path delete + new-path import refreshes"
    );

    // F. Same-library multi-version upgrade isolation: two targets in Movies (1080p + Extended)
    //    sharing the same folder; upgrading 1080p leaves Extended completely untouched.
    let isolated = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "LotR Fellowship".to_string(),
            year: Some(2001),
            overview: None,
            status: Some("Released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(178),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "120".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let vt_theatrical = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: isolated.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Theatrical".to_string(),
            folder_path: "LotR Fellowship (2001)".to_string(),
            quality_profile_id: Some(movie_1080_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("Theatrical".to_string()),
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
    let vt_extended = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: isolated.id,
            library_id: mov_std.id,
            root_folder_id: mov_std_rf.id,
            label: "Extended".to_string(),
            folder_path: "LotR Fellowship (2001)".to_string(),
            quality_profile_id: Some(movie_1080_prof),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("Extended".to_string()),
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

    let s_th_v1 = dl_dir.join("LotR.Fellowship.2001.Theatrical.1080p.WEB-DL.x264-V1.mkv");
    let s_ex_v1 = dl_dir.join("LotR.Fellowship.2001.Extended.1080p.BluRay.x264-V1.mkv");
    let s_th_v2 = dl_dir.join("LotR.Fellowship.2001.Theatrical.1080p.BluRay.x264-V2.mkv");
    std::fs::write(&s_th_v1, b"theatrical-v1").unwrap();
    std::fs::write(&s_ex_v1, b"extended-v1").unwrap();
    std::fs::write(&s_th_v2, b"theatrical-v2-upgrade").unwrap();

    let r_th1 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_th_v1,
            version_target_id: vt_theatrical.summary.id,
            episode_ids: vec![],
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
    let r_ex1 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_ex_v1,
            version_target_id: vt_extended.summary.id,
            episode_ids: vec![],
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
    let r_th2 = rt
        .importer
        .import_file(ImportFileRequest {
            source_path: s_th_v2,
            version_target_id: vt_theatrical.summary.id,
            episode_ids: vec![],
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

    assert!(r_th2.is_upgrade);
    assert!(!r_th1.destination_path.exists());
    assert!(r_th2.destination_path.exists());
    assert!(
        r_ex1.destination_path.exists(),
        "upgrading Theatrical version must not disturb Extended version in shared folder"
    );
    assert_eq!(
        std::fs::read(&r_ex1.destination_path).unwrap(),
        b"extended-v1"
    );
}

