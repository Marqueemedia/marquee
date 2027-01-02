//! Quality profile CRUD/sync, release profiles, target multi-version rollups, and monitoring preset tests.

use super::*;

#[tokio::test]
async fn quality_service_crud_cache_invalidation_presets_and_sync_persistence() {
    let (_dir, rt) = test_runtime().await;

    // 1. Seeded quality definitions & size limit presets (17 movie + 17 series = 34 total)
    let defs = rt.quality.list_quality_definitions().await.unwrap();
    assert_eq!(defs.len(), 34);
    let movie_defs = rt
        .quality
        .list_quality_definitions_filtered(Some("movie"))
        .await
        .unwrap();
    let series_defs = rt
        .quality
        .list_quality_definitions_filtered(Some("series"))
        .await
        .unwrap();
    assert_eq!(movie_defs.len(), 17);
    assert_eq!(series_defs.len(), 17);
    assert!(matches!(
        rt.quality.list_quality_definitions_filtered(Some("bogus")).await,
        Err(CoreError::Validation {
            field: Some(ref f),
            ..
        }) if f == "media_type"
    ));
    assert!(matches!(
        rt.quality
            .apply_size_limit_preset_for_media_type("compact", Some("bogus"))
            .await,
        Err(CoreError::Validation {
            field: Some(ref f),
            ..
        }) if f == "media_type"
    ));
    assert_eq!(
        rt.quality
            .global_size_limits_for_media_type("any")
            .await
            .unwrap()
            .tiers
            .len(),
        17
    );
    let compact_defs = rt.quality.apply_size_limit_preset("compact").await.unwrap();
    let remux_def = compact_defs
        .iter()
        .find(|d| d.quality_name == "Remux-2160p")
        .unwrap();
    assert_eq!(remux_def.min_mb_per_min, 150.0);

    let err_bounds = rt
        .quality
        .update_quality_definition(
            remux_def.id,
            UpdateQualityDefinitionInput {
                title: Some("Remux UHD".to_string()),
                min_mb_per_min: 100.0,
                max_mb_per_min: Some(50.0),
                preferred_mb_per_min: None,
            },
        )
        .await;
    assert!(matches!(err_bounds, Err(CoreError::Validation { .. })));

    // 2. Custom Format CRUD + CompiledRuleset caching & epoch invalidation
    let ruleset1 = rt.quality.compiled_ruleset().await.unwrap();
    let ruleset2 = rt.quality.compiled_ruleset().await.unwrap();
    assert!(Arc::ptr_eq(&ruleset1, &ruleset2));

    let hdr_cf = rt
        .quality
        .create_custom_format(SaveCustomFormatInput {
            name: "HDR10".to_string(),
            description: Some("HDR10 releases".to_string()),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "HDR10".to_string(),
                condition_type: "hdr".to_string(),
                pattern: "^HDR10$".to_string(),
                negate: false,
                required: true,
            }],
        })
        .await
        .unwrap();
    assert!(hdr_cf.compile_warnings.is_empty());

    let ruleset3 = rt.quality.compiled_ruleset().await.unwrap();
    assert!(!Arc::ptr_eq(&ruleset2, &ruleset3));
    assert_eq!(
        ruleset3.custom_formats.len(),
        ruleset2.custom_formats.len() + 1
    );

    // 3. Advanced & Simple QualityProfile CRUD + validation
    let adv_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "HD Bluray + WEB".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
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
                    name: "WEBDL-1080p".to_string(),
                    allowed: true,
                    min_mb_per_min: None,
                    max_mb_per_min: None,
                    group: Some("WEB 1080p".to_string()),
                },
            ],
            format_scores: BTreeMap::from([(hdr_cf.id, 500)]),
            simple_config: None,
        })
        .await
        .unwrap();

    let simple_prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Simple 4K HDR".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "WEBDL-2160p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig::default()),
        })
        .await
        .unwrap();
    assert_eq!(simple_prof.mode, ProfileMode::Simple);
    assert!(simple_prof.simple_config.is_some());

    let eval = rt
        .quality
        .score_release_for_profile(
            adv_prof.id,
            "Movie.2024.1080p.BluRay.HDR10.x264-GRP",
            &ScoreContext::default(),
        )
        .await
        .unwrap();
    assert!(eval.accepted);
    assert_eq!(eval.custom_format_score, 500);

    // 4. Release Profiles + Delay Profiles (default guard & promotion) + TagSummary counts
    let t_anime = rt.tags.create("anime").await.unwrap();
    let bad_rp = rt
        .quality
        .create_release_profile(SaveReleaseProfileInput {
            name: "InvalidRegex".to_string(),
            enabled: true,
            media_type: marquee_domain::RuleMediaScope::Any,
            required: vec!["/[unclosed/".to_string()],
            ignored: vec![],
            indexer_id: None,
            tag_ids: vec![],
        })
        .await;
    assert!(matches!(bad_rp, Err(CoreError::Validation { .. })));

    let rp = rt
        .quality
        .create_release_profile(SaveReleaseProfileInput {
            name: "Prefer x265".to_string(),
            enabled: true,
            media_type: marquee_domain::RuleMediaScope::Any,
            required: vec!["x265".to_string(), "  x265  ".to_string()],
            ignored: vec!["CAM".to_string()],
            indexer_id: None,
            tag_ids: vec![t_anime.id],
        })
        .await
        .unwrap();
    assert_eq!(rp.required, vec!["x265"]);

    let ruleset4 = rt.quality.compiled_ruleset().await.unwrap();
    assert_eq!(ruleset4.release_profiles.len(), 1);

    let dps = rt.quality.list_delay_profiles().await.unwrap();
    let default_dp = dps.iter().find(|d| d.is_default).unwrap();
    assert!(matches!(
        rt.quality.delete_delay_profile(default_dp.id).await,
        Err(CoreError::Validation { .. })
    ));

    let promoted_dp = rt
        .quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Usenet First".to_string(),
            priority: 10,
            enabled: true,
            is_default: true,
            media_type: marquee_domain::RuleMediaScope::Any,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: PreferredProtocol::Usenet,
            usenet_delay_mins: 60,
            torrent_delay_mins: 180,
            fallback_protocol_delay_mins: 30,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: Some(1000),
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(promoted_dp.is_default);
    let old_dp_reloaded = rt.quality.get_delay_profile(default_dp.id).await.unwrap();
    assert!(!old_dp_reloaded.is_default);

    rt.quality
        .create_delay_profile(SaveDelayProfileInput {
            name: "Anime Tagged Delay".to_string(),
            priority: 20,
            enabled: true,
            is_default: false,
            media_type: marquee_domain::RuleMediaScope::Any,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: PreferredProtocol::Torrent,
            usenet_delay_mins: 0,
            torrent_delay_mins: 0,
            fallback_protocol_delay_mins: 0,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: None,
            tag_ids: vec![t_anime.id],
        })
        .await
        .unwrap();

    let tag_usages = rt
        .tags
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.id == t_anime.id)
        .unwrap();
    assert_eq!(tag_usages.delay_profiles, 1);
    assert_eq!(tag_usages.release_profiles, 1);
    assert_eq!(tag_usages.total_usages, 2);

    // 5. Sync Sources + idempotent apply_sync_bundle
    let src = rt
        .quality
        .create_sync_source(SaveProfileSyncSourceInput {
            name: "TRaSH Movies".to_string(),
            kind: "trash".to_string(),
            repo_url: "https://github.com/TRaSH-Guides/Guides".to_string(),
            branch: "master".to_string(),
            media_type: "movies".to_string(),
            enabled: true,
            selected_profiles: vec![],
            sync_policy: "overwrite".to_string(),
        })
        .await
        .unwrap();

    let bundle = QualitySyncResult {
        kind: "trash".to_string(),
        skipped_not_modified: false,
        etag: Some("\"sha-1\"".to_string()),
        custom_formats: vec![SyncedCustomFormat {
            external_id: "trash:cf-dv".to_string(),
            name: "DV".to_string(),
            description: Some("Dolby Vision".to_string()),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "DV".to_string(),
                condition_type: "hdr".to_string(),
                pattern: "^DV$".to_string(),
                negate: false,
                required: true,
            }],
            source: "trash".to_string(),
            trash_scores: BTreeMap::new(),
        }],
        profiles: vec![SyncedQualityProfile {
            external_id: "trash:prof-uhd".to_string(),
            external_slug: None,
            name: "TRaSH UHD".to_string(),
            media_type: "movies".to_string(),
            language: None,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "Bluray-2160p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::from([("trash:cf-dv".to_string(), 1500)]),
            trash_score_set: None,
            format_items: BTreeMap::new(),
            source: "trash".to_string(),
        }],
        warnings: vec![],
    };

    let apply1 = rt
        .quality
        .apply_sync_bundle(Some(src.id), &bundle)
        .await
        .unwrap();
    assert_eq!(apply1.custom_formats_upserted, 1);
    assert_eq!(apply1.profiles_upserted, 1);

    let synced_prof = rt
        .quality
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.external_id.as_deref() == Some("trash:prof-uhd"))
        .expect("synced TRaSH profile");
    assert_eq!(synced_prof.default_label, None);
    let updated_prof = rt
        .quality
        .update_profile(
            synced_prof.id,
            SaveQualityProfileInput {
                name: synced_prof.name.clone(),
                default_label: Some("4K TRaSH".to_string()),
                media_type: synced_prof.media_type,
                language: synced_prof.language.clone(),
                mode: synced_prof.mode,
                upgrade_allowed: synced_prof.upgrade_allowed,
                cutoff_quality: synced_prof.cutoff_quality.clone(),
                min_format_score: synced_prof.min_format_score,
                cutoff_format_score: synced_prof.cutoff_format_score,
                min_upgrade_increment: synced_prof.min_upgrade_increment,
                qualities: synced_prof.qualities.clone(),
                format_scores: synced_prof.format_scores.clone(),
                simple_config: synced_prof.simple_config.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(updated_prof.default_label.as_deref(), Some("4K TRaSH"));

    let apply2 = rt
        .quality
        .apply_sync_bundle(Some(src.id), &bundle)
        .await
        .unwrap();
    assert_eq!(apply2.custom_formats_upserted, 1);
    let after_resync = rt.quality.get_profile(synced_prof.id).await.unwrap();
    assert_eq!(
        after_resync.default_label.as_deref(),
        Some("4K TRaSH"),
        "re-syncing a quality profile must preserve admin-configured default_label"
    );
    let synced_src = rt
        .quality
        .list_sync_sources()
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.id == src.id)
        .unwrap();
    assert_eq!(synced_src.last_status.as_deref(), Some("ok"));
}
#[tokio::test]
async fn target_service_movie_multi_version_rollups_bulk_update_and_exclusions() {
    let (_dir, rt) = test_runtime().await;

    let cf_dv = rt
        .quality
        .create_custom_format(SaveCustomFormatInput {
            name: "Dolby Vision".to_string(),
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

    let qp = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "1080p Target Profile".to_string(),
            media_type: VirtualMediaType::Any,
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

    let tag_4k = rt.tags.create("4k").await.unwrap();
    let tag_lib = rt.tags.create("default-tag").await.unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(qp.id),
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
            root_folders: vec!["/media/movies".to_string()],
            default_tag_ids: vec![tag_lib.id],
        })
        .await
        .unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Series".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(qp.id),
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
            root_folders: vec!["/media/tv".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let mov_item = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "329865".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    // Cross-library mismatch & wrong root folder rejected
    let bad_cross = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Bad".to_string(),
            folder_path: "/media/tv/Arrival".to_string(),
            quality_profile_id: Some(qp.id),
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
    assert!(matches!(bad_cross, Err(CoreError::Validation { .. })));

    let bad_rf = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov_item.id,
            library_id: mov_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "BadRF".to_string(),
            folder_path: "/media/movies/Arrival".to_string(),
            quality_profile_id: Some(qp.id),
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
    assert!(matches!(bad_rf, Err(CoreError::Validation { .. })));

    // Two version targets on the same movie (multi-version!)
    let vt_1080 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov_item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "/media/movies/Arrival (2016)".to_string(),
            quality_profile_id: Some(qp.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: true,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    assert_eq!(vt_1080.summary.tag_ids, vec![tag_lib.id]);
    assert_eq!(vt_1080.summary.missing_monitored_count, 1);

    let vt_hdr = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov_item.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "HDR Edition".to_string(),
            folder_path: "/media/movies/Arrival (2016) [HDR]".to_string(),
            quality_profile_id: Some(qp.id),
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("IMAX".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_4k.id],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Register below-cutoff movie file -> cutoff_met = false, missing = 0
    let mov_file = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: vt_1080.summary.id,
            relative_path: "Arrival.2016.1080p.WEB-DL.mkv".to_string(),
            size_bytes: 5_000_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("h264".to_string()),
            hdr_format: None,
            audio_codec: Some("eac3".to_string()),
            audio_channels: Some("5.1".to_string()),
            audio_languages: Some("eng".to_string()),
            subtitle_languages: None,
            release_group: Some("GRP".to_string()),
            quality_source: Some("WEB-DL".to_string()),
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: Some("Arrival.2016.1080p.WEB-DL.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();
    let d1 = rt.targets.get_target(vt_1080.summary.id).await.unwrap();
    assert_eq!(d1.summary.file_count, 1);
    assert_eq!(d1.summary.missing_monitored_count, 0);
    assert!(!d1.summary.cutoff_met);

    // Updating the QualityProfile cutoff_format_score + upgrade_allowed = false triggers recompute_profile_cutoffs job!
    rt.quality
        .update_profile(
            qp.id,
            SaveQualityProfileInput {
                default_label: None,
                language: "any".to_string(),
                name: "1080p Target Profile".to_string(),
                media_type: VirtualMediaType::Any,
                mode: ProfileMode::Advanced,
                upgrade_allowed: false,
                cutoff_quality: "Bluray-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: qp.qualities.clone(),
                format_scores: BTreeMap::from([(cf_dv.id, 500)]),
                simple_config: None,
            },
        )
        .await
        .unwrap();

    let executed = rt.jobs.dispatch_due_once(&rt).await.unwrap();
    assert_eq!(executed, 1);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let jobs_page = rt.jobs.list(PageRequest::default(), None, None).await.unwrap();
        if !jobs_page
            .items
            .iter()
            .any(|j| matches!(j.state, JobState::Queued | JobState::Running))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for recompute job to finish"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let d1_recomputed = rt.targets.get_target(vt_1080.summary.id).await.unwrap();
    assert!(d1_recomputed.summary.cutoff_met);
    let jobs_list = rt
        .jobs
        .list(PageRequest::default(), None, None)
        .await
        .unwrap();
    assert!(jobs_list.items.iter().any(|j| j.state == JobState::Succeeded));

    // Delete file -> rollups revert cleanly
    rt.targets.remove_media_file(mov_file.id).await.unwrap();
    let d1_removed = rt.targets.get_target(vt_1080.summary.id).await.unwrap();
    assert_eq!(d1_removed.summary.file_count, 0);
    assert_eq!(d1_removed.summary.missing_monitored_count, 1);

    // Bulk update + list wanted
    rt.targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids: vec![vt_1080.summary.id, vt_hdr.summary.id],
            monitored: Some(true),
            add_tag_ids: vec![tag_4k.id],
            ..Default::default()
        })
        .await
        .unwrap();
    let tagged_list = rt
        .targets
        .list_targets(
            TargetListFilter {
                tag_id: Some(tag_4k.id),
                wanted_missing: true,
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(tagged_list.total, 2);

    // Delete target with add_import_exclusion = true
    rt.targets.delete_target(vt_hdr.summary.id, false, true).await.unwrap();
    assert!(rt.targets.is_excluded(MediaType::Movie, 329865).await.unwrap());
    assert!(matches!(
        rt.targets
            .add_import_exclusion(AddImportExclusionInput {
                media_type: MediaType::Movie,
                tmdb_id: Some(329865),
                tvdb_id: None,
                title: "Arrival".to_string(),
                year: Some(2016),
            })
            .await,
        Err(CoreError::Conflict(_))
    ));
    let excl_page = rt.targets.list_import_exclusions(PageRequest::default()).await.unwrap();
    assert_eq!(excl_page.total, 1);
    rt.targets
        .remove_import_exclusion(excl_page.items[0].id)
        .await
        .unwrap();

}
#[tokio::test]
async fn target_service_series_monitor_presets_multi_episode_and_sync_backfill() {
    let (_dir, rt) = test_runtime().await;
    let qp = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "1080p Target Profile".to_string(),
            media_type: VirtualMediaType::Any,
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
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Series".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(qp.id),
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
            root_folders: vec!["/media/tv".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Series presets + S01E01-E02 multi-episode file + backfill on sync_seasons_and_episodes
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    let past_ts = Utc::now() - ChronoDuration::days(30);
    let future_ts = Utc::now() + ChronoDuration::days(30);
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Special".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: Some(past_ts),
                        runtime_mins: None,
                    }],
                },
                UpsertSeasonInput {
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
                            title: Some("Good News About Hell".to_string()),
                            overview: None,
                            air_date: None,
                            air_timestamp: Some(past_ts),
                            runtime_mins: Some(57),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            tvdb_id: None,
                            absolute_number: None,
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Half Loop".to_string()),
                            overview: None,
                            air_date: None,
                            air_timestamp: Some(past_ts),
                            runtime_mins: Some(55),
                        },
                    ],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Hello, Ms. Cobel".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: Some(future_ts),
                        runtime_mins: Some(50),
                    }],
                },
            ],
            Some(&rt.quality),
        )
        .await
        .unwrap();

    let show_detail = rt.catalog.get_item(show.id).await.unwrap();
    let ep_s1e1 = show_detail.seasons[1].episodes[0].id;
    let ep_s1e2 = show_detail.seasons[1].episodes[1].id;

    let show_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "/media/tv/Severance".to_string(),
            quality_profile_id: Some(qp.id),
            monitored: true,
            monitor_preset: MonitorPreset::Pilot,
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
    assert_eq!(show_vt.summary.monitored_episode_count, 1);

    // Check remaining MonitorPresets
    let fut = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::Future)
        .await
        .unwrap();
    assert_eq!(fut.summary.monitored_episode_count, 1);
    let latest = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::LatestSeason)
        .await
        .unwrap();
    assert_eq!(latest.summary.monitored_episode_count, 1);
    let first = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::FirstSeason)
        .await
        .unwrap();
    assert_eq!(first.summary.monitored_episode_count, 2);

    // Multi-episode file covers S01E01 + S01E02
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: show_vt.summary.id,
            relative_path: "Season 01/Severance.S01E01-E02.1080p.BluRay.DV.mkv".to_string(),
            size_bytes: 8_000_000_000,
            part_number: None,
            resolution: Some("1080p".to_string()),
            video_codec: Some("hevc".to_string()),
            hdr_format: Some("DV".to_string()),
            audio_codec: Some("truehd".to_string()),
            audio_channels: Some("7.1".to_string()),
            audio_languages: Some("eng".to_string()),
            subtitle_languages: None,
            release_group: Some("GRP".to_string()),
            quality_source: Some("BluRay".to_string()),
            quality_tier: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(500),
            edition: None,
            original_filename: Some("Severance.S01E01-E02.1080p.BluRay.DV.mkv".to_string()),
            indexer_flags: vec![],
            revision: None,
            media_info_json: None,
            episode_ids: vec![ep_s1e1, ep_s1e2],
        })
        .await
        .unwrap();
    let after_multi = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    assert_eq!(after_multi.summary.available_episode_count, 2);
    assert_eq!(after_multi.summary.missing_monitored_count, 0);
    assert!(after_multi.summary.cutoff_met);

    // Missing / Existing / None presets
    let existing_mon = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::Existing)
        .await
        .unwrap();
    assert_eq!(existing_mon.summary.monitored_episode_count, 2);
    let missing_mon = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::Missing)
        .await
        .unwrap();
    assert_eq!(missing_mon.summary.monitored_episode_count, 1);
    let none_mon = rt
        .targets
        .apply_monitor_preset(show_vt.summary.id, MonitorPreset::None)
        .await
        .unwrap();
    assert_eq!(none_mon.summary.monitored_episode_count, 0);

    // Syncing new episode backfills version_target_episodes and recomputes rollups when preset = All
    rt.targets
        .update_target(
            show_vt.summary.id,
            UpdateVersionTargetInput {
                monitor_preset: Some(MonitorPreset::All),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sync_backfill = rt
        .catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 2,
                name: Some("Season 2".to_string()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 2,
                    tvdb_id: None,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("Goodbye, Mrs. Selvig".to_string()),
                    overview: None,
                    air_date: None,
                    air_timestamp: Some(future_ts),
                    runtime_mins: Some(50),
                }],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    assert_eq!(sync_backfill.target_episodes_added, 1);
    assert_eq!(sync_backfill.targets_recomputed, 1);

    rt.targets
        .set_season_monitoring(show_vt.summary.id, 2, true)
        .await
        .unwrap();
    let after_backfill = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    assert_eq!(after_backfill.episodes.len(), 5);
}
#[tokio::test]
async fn quality_profile_validation_release_profile_tag_guard_and_sync_bundle_protection() {
    let (_dir, rt) = test_runtime().await;

    // 1. Unknown size limit preset is rejected (not silently mapped to trash) + preferred clamping
    let invalid_preset = rt.quality.apply_size_limit_preset("unknown_preset").await;
    assert!(matches!(invalid_preset, Err(CoreError::Validation { .. })));

    let defs = rt.quality.list_quality_definitions().await.unwrap();
    let web1080 = defs
        .iter()
        .find(|d| d.quality_name == "WEBDL-1080p")
        .unwrap()
        .clone();
    rt.quality
        .update_quality_definition(
            web1080.id,
            UpdateQualityDefinitionInput {
                title: None,
                min_mb_per_min: 1.0,
                max_mb_per_min: Some(200.0),
                preferred_mb_per_min: Some(150.0),
            },
        )
        .await
        .unwrap();
    let compact_defs = rt.quality.apply_size_limit_preset("compact").await.unwrap();
    let clamped = compact_defs
        .into_iter()
        .find(|d| d.quality_name == "WEBDL-1080p")
        .unwrap();
    if let (Some(max), Some(pref)) = (clamped.max_mb_per_min, clamped.preferred_mb_per_min) {
        assert!(pref <= max && pref >= clamped.min_mb_per_min);
    }

    // 2. Simple -> Advanced clears simple_config + cutoff_quality must match configured tier/group
    let bad_cutoff = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Bad Cutoff".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "Bluray-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::new(),
            simple_config: None,
        })
        .await;
    assert!(matches!(bad_cutoff, Err(CoreError::Validation { .. })));

    let simple_p = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Switchable Profile".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "Bluray-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            }],
            format_scores: BTreeMap::new(),
            simple_config: Some(SimpleProfileConfig::default()),
        })
        .await
        .unwrap();
    assert!(simple_p.simple_config.is_some());

    let switched = rt
        .quality
        .update_profile(
            simple_p.id,
            SaveQualityProfileInput {
                default_label: None,
                language: "any".to_string(),
                name: "Switchable Profile".to_string(),
                media_type: VirtualMediaType::Any,
                mode: ProfileMode::Advanced,
                upgrade_allowed: true,
                cutoff_quality: "Bluray-1080p".to_string(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_increment: 1,
                qualities: simple_p.qualities.clone(),
                format_scores: BTreeMap::new(),
                simple_config: Some(SimpleProfileConfig::default()),
            },
        )
        .await
        .unwrap();
    assert_eq!(switched.mode, ProfileMode::Advanced);
    assert!(switched.simple_config.is_none());

    // 3. Tag deletion blocked when sole tag on enabled Release Profile & allowed when disabled/multi-tagged
    let sole_tag = rt.tags.create("anime-sole").await.unwrap();
    let rp = rt
        .quality
        .create_release_profile(SaveReleaseProfileInput {
            name: "Anime Only".to_string(),
            enabled: true,
            media_type: marquee_domain::RuleMediaScope::Any,
            required: vec!["subs".to_string()],
            ignored: vec![],
            indexer_id: None,
            tag_ids: vec![sole_tag.id],
        })
        .await
        .unwrap();
    let _ = rt.quality.compiled_ruleset().await.unwrap();
    let blocked_del = rt.tags.delete(sole_tag.id).await;
    assert!(matches!(blocked_del, Err(CoreError::Conflict(_))));
    rt.quality.delete_release_profile(rp.id).await.unwrap();
    rt.tags.delete(sole_tag.id).await.unwrap();

    // 4. apply_sync_bundle does not overwrite custom CF/profile with different source
    let custom_cf = rt
        .quality
        .create_custom_format(SaveCustomFormatInput {
            name: "Shared CF Name".to_string(),
            description: Some("User custom CF".to_string()),
            include_when_renaming: false,
            conditions: vec![FormatCondition {
                name: "x265".to_string(),
                condition_type: "video_codec".to_string(),
                pattern: "x265".to_string(),
                negate: false,
                required: true,
            }],
        })
        .await
        .unwrap();
    let sync_res = rt
        .quality
        .apply_sync_bundle(
            None,
            &QualitySyncResult {
                kind: "trash".to_string(),
                skipped_not_modified: false,
                etag: None,
                custom_formats: vec![SyncedCustomFormat {
                    external_id: "trash:shared-cf".to_string(),
                    name: "Shared CF Name".to_string(),
                    description: Some("Synced CF".to_string()),
                    include_when_renaming: false,
                    conditions: vec![FormatCondition {
                        name: "x264".to_string(),
                        condition_type: "video_codec".to_string(),
                        pattern: "x264".to_string(),
                        negate: false,
                        required: true,
                    }],
                    source: "trash".to_string(),
                    trash_scores: BTreeMap::new(),
                }],
                profiles: vec![],
                warnings: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(sync_res.custom_formats_upserted, 1);
    let custom_cf_after = rt
        .quality
        .list_custom_formats()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.id == custom_cf.id)
        .unwrap();
    assert_eq!(custom_cf_after.source, "custom");
    assert_eq!(custom_cf_after.description.as_deref(), Some("User custom CF"));

}
#[tokio::test]
async fn series_anime_conflict_and_episode_sync_respects_cutoff() {
    let (_dir, rt) = test_runtime().await;
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV H".to_string(),
            media_type: MediaType::Series,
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
            root_folders: vec!["/media/tv-h".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Series <-> Anime conflict when target exists, and sync_seasons_and_episodes(None) respects cutoff
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            series_type: SeriesType::Standard,
            title: "Show Flip Guard".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "884422".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let prof_for_show = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Show Sync Cutoff".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 100,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "Bluray-1080p".to_string(),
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
    let show_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Show".to_string(),
            folder_path: "Show Flip Guard (2025)".to_string(),
            quality_profile_id: Some(prof_for_show.id),
            monitored: true,
            monitor_preset: MonitorPreset::Future,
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
    let today_str = Utc::now().format("%Y-%m-%d").to_string();
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: None,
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
                        title: Some("Same Day".to_string()),
                        overview: None,
                        air_date: Some(today_str),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Bad Date".to_string()),
                        overview: None,
                        air_date: Some("TBA".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();
    let show_detail = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    let ep1 = show_detail.episodes.iter().find(|e| e.episode_number == 1).unwrap();
    let ep2 = show_detail.episodes.iter().find(|e| e.episode_number == 2).unwrap();
    assert!(ep1.monitored, "same-day air_date should be monitored under MonitorPreset::Future");
    assert!(!ep2.monitored, "unparseable air_date must not be treated as future");

    // Flipping Series -> Anime rejected when targets exist
    let flip = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            series_type: SeriesType::Anime,
            title: "Show Flip Guard".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("ja".to_string()),
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::Absolute,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "884422".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await;
    assert!(matches!(flip, Err(CoreError::Conflict(_))));
}
#[tokio::test]
async fn monitoring_season_or_episode_promotes_unmonitored_parent_target_without_changing_siblings() {
    let (_tmp, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Promo Test".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::None,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/media/tv".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            series_type: SeriesType::Standard,
            title: "Promo Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "991122".to_string())],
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
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-01-01".to_string()),
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S1E1".to_string()),
                        overview: None,
                        air_date: Some("2026-12-15".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2026-12-01".to_string()),
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("S2E1".to_string()),
                        overview: None,
                        air_date: Some("2026-12-16".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
            ],
            Some(&rt.quality),
        )
        .await
        .unwrap();

    let target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            folder_path: "/media/tv/Promo Show".to_string(),
            label: "Standard".to_string(),
            edition: None,
            preferred_language: None,
            quality_profile_id: None,
            monitored: false,
            monitor_preset: MonitorPreset::None,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    assert!(!target.summary.monitored);
    assert!(target.episodes.iter().all(|e| !e.monitored));

    // Monitor Season 2 on an unmonitored parent target -> promotes parent, leaves Season 1 unmonitored.
    let updated = rt
        .targets
        .set_season_monitoring(target.summary.id, 2, true)
        .await
        .unwrap();

    assert!(updated.summary.monitored, "parent target must be promoted to monitored");
    let s1 = updated.episodes.iter().find(|e| e.season_number == 1).unwrap();
    let s2 = updated.episodes.iter().find(|e| e.season_number == 2).unwrap();
    assert!(!s1.monitored, "sibling Season 1 must remain unmonitored");
    assert!(s2.monitored, "Season 2 must be monitored");

    // Calendar (include_unmonitored = false) must return only Season 2.
    let start = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
    let end = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap();
    let cal = rt.read_models.calendar(start, end, false).await.unwrap();
    assert_eq!(cal.len(), 1);
    assert_eq!(cal[0].season_number, Some(2));
}

#[tokio::test]
async fn phase0_tvdb_only_exclusion_and_monitor_new_items_none() {
    let (_dir, rt) = test_runtime().await;

    // 1. TVDB-only exclusion persists with tmdb_id = None and matches is_excluded_any.
    let saved_ex = rt
        .targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Series,
            tmdb_id: None,
            tvdb_id: Some(778899),
            title: "TVDB Only Show".to_string(),
            year: Some(2024),
        })
        .await
        .unwrap();
    assert_eq!(saved_ex.tmdb_id, None);
    assert_eq!(saved_ex.tvdb_id, Some(778899));
    assert!(
        rt.targets
            .is_excluded_any(MediaType::Series, None, Some(778899))
            .await
            .unwrap()
    );
    assert!(
        !rt.targets
            .is_excluded_any(MediaType::Series, Some(778899), None)
            .await
            .unwrap()
    );

    // 2. Release profile media_type scoping filters Movie vs Series cleanly.
    let rp = rt
        .quality
        .create_release_profile(SaveReleaseProfileInput {
            name: "Series Only RP".to_string(),
            enabled: true,
            media_type: marquee_domain::RuleMediaScope::Series,
            required: vec!["PROPER".to_string()],
            ignored: vec![],
            indexer_id: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert_eq!(rp.media_type, marquee_domain::RuleMediaScope::Series);
    let ruleset = rt.quality.compiled_ruleset().await.unwrap();
    assert!(
        marquee_domain::quality::evaluate_release_profiles_for_media_type(
            "Movie.2025.1080p.WEB-DL-GRP",
            None,
            &[],
            Some(MediaType::Movie),
            &ruleset,
        )
        .is_empty()
    );
    assert!(
        !marquee_domain::quality::evaluate_release_profiles_for_media_type(
            "Show.S01E01.1080p.WEB-DL-GRP",
            None,
            &[],
            Some(MediaType::Series),
            &ruleset,
        )
        .is_empty()
    );

    // 3. monitor_new_items = None honors monitor_preset on initial sync, leaves subsequent episodes unmonitored.
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Phase0".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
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
            root_folders: vec!["/tmp/tv-p0".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Ongoing Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: None,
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
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Ongoing Show".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::None,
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

    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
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
                    title: Some("Ep 1".to_string()),
                    overview: None,
                    air_date: Some("2025-01-01".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                }],
            }],
            None,
        )
        .await
        .unwrap();
    let after_s1 = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert!(after_s1.episodes[0].monitored, "initial sync must honor monitor_preset=All");

    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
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
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2025-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".to_string()),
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
                        title: Some("S2 Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2026-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();
    let after_s2 = rt.targets.get_target(vt.summary.id).await.unwrap();
    let ep_s2 = after_s2.episodes.iter().find(|e| e.season_number == 2).unwrap();
    assert!(!ep_s2.monitored, "subsequent sync must leave new episodes unmonitored when monitor_new_items=None");
}

#[tokio::test]
async fn manual_readd_clears_import_exclusion_while_scan_preserves_it() {
    let (_dir, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Excl".into(),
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
            root_folders: vec!["/tmp/movies-excl".into()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Excluded Film".into(),
            year: Some(2023),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".into()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "554433".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    rt.targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Movie,
            tmdb_id: Some(554433),
            tvdb_id: None,
            title: "Excluded Film".into(),
            year: Some(2023),
        })
        .await
        .unwrap();

    // Scan source must leave the exclusion intact.
    let scan_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "ScanCopy".into(),
            folder_path: "Excluded Film (2023) [Scan]".into(),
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
            inherit_library_default_tags: Some(false),
        })
        .await
        .unwrap();
    assert!(
        rt.targets
            .is_excluded(MediaType::Movie, 554433)
            .await
            .unwrap()
    );
    rt.targets
        .delete_target(scan_vt.summary.id, false, false)
        .await
        .unwrap();

    // Deleting the last target prunes the orphaned media_item; re-upsert before manual re-add.
    let movie_readd = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Excluded Film".into(),
            year: Some(2023),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".into()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "554433".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    // Manual re-add must clear the matching exclusion atomically.
    let _manual_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_readd.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "Excluded Film (2023)".into(),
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
            inherit_library_default_tags: Some(false),
        })
        .await
        .unwrap();
    assert!(
        !rt.targets
            .is_excluded(MediaType::Movie, 554433)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn first_season_monitor_new_items_all_and_seasons_monitoring_over_500_eps() {
    let (_dir, rt) = test_runtime().await;
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Long".into(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::FirstSeason,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: true,
            root_folders: vec!["/tmp/tv-long".into()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "FirstSeason Show".into(),
            year: Some(2024),
            overview: None,
            status: Some("continuing".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("en".into()),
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
    let s1_eps: Vec<UpsertEpisodeInput> = (1..=3)
        .map(|n| UpsertEpisodeInput {
            episode_number: n,
            tvdb_id: None,
            absolute_number: Some(n),
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            title: Some(format!("S1E{n}")),
            overview: None,
            air_date: Some("2024-01-01".into()),
            air_timestamp: None,
            runtime_mins: Some(24),
        })
        .collect();
    rt.catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: s1_eps.clone(),
            }],
            None,
        )
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "FirstSeason Show".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::FirstSeason,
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

    // Subsequent sync adds Season 2 (505 episodes) -> must be monitored when monitor_new_items=All
    // AND set_seasons_monitoring must chunk cleanly above 500 episodes.
    let s2_eps: Vec<UpsertEpisodeInput> = (1..=505)
        .map(|n| UpsertEpisodeInput {
            episode_number: n,
            tvdb_id: None,
            absolute_number: Some(3 + n),
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            title: Some(format!("S2E{n}")),
            overview: None,
            air_date: Some("2025-01-01".into()),
            air_timestamp: None,
            runtime_mins: Some(24),
        })
        .collect();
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
                    episodes: s1_eps,
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Season 2".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: s2_eps,
                },
            ],
            None,
        )
        .await
        .unwrap();
    let after_sync = rt.targets.get_target(vt.summary.id).await.unwrap();
    let s2_after: Vec<_> = after_sync
        .episodes
        .iter()
        .filter(|e| e.season_number == 2)
        .collect();
    assert_eq!(s2_after.len(), 505);
    assert!(
        s2_after.iter().all(|e| e.monitored),
        "first_season + monitor_new_items=all must monitor newly synced Season 2 episodes"
    );

    let unmon = rt
        .targets
        .set_seasons_monitoring(vt.summary.id, &[2], false)
        .await
        .unwrap();
    assert!(
        unmon
            .episodes
            .iter()
            .filter(|e| e.season_number == 2)
            .all(|e| !e.monitored)
    );
}

#[tokio::test]
async fn diff_review_targets_exclusions_folder_collision_and_none_preset_sync() {
    let (_dir, rt) = test_runtime().await;
    let movie_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".into(),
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
            is_default: true,
            root_folders: vec!["/media/movies".into()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let anime_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Anime".into(),
            media_type: MediaType::Anime,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::None,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/media/anime".into()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // H-7: Adding a movie via SourceKind::ArrApi clears matching import exclusion.
    rt.targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Movie,
            tmdb_id: Some(777001),
            tvdb_id: None,
            title: "ArrApi Movie".into(),
            year: Some(2025),
        })
        .await
        .unwrap();
    assert!(rt.targets.is_excluded(MediaType::Movie, 777001).await.unwrap());
    let mov = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "ArrApi Movie".into(),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "777001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    rt.targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "ArrApi Movie (2025)".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::ArrApi,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();
    assert!(
        !rt.targets.is_excluded(MediaType::Movie, 777001).await.unwrap(),
        "SourceKind::ArrApi target creation must clear matching import exclusion"
    );

    // M-5: Relative folder_path collides with root-prefixed absolute folder_path on same root.
    let mov2 = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Collide Film".into(),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "777002".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let collide_err = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: mov2.id,
            library_id: movie_lib.id,
            root_folder_id: movie_lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: "/media/movies/ArrApi Movie (2025)".into(),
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
        .unwrap_err();
    assert!(matches!(collide_err, CoreError::Conflict(_)));

    // M-2: Creating an Anime target clears a Series exclusion sharing the same TVDB ID.
    rt.targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: MediaType::Series,
            tmdb_id: None,
            tvdb_id: Some(888001),
            title: "Anime Show".into(),
            year: Some(2025),
        })
        .await
        .unwrap();
    assert!(
        rt.targets
            .is_excluded_any(MediaType::Series, None, Some(888001))
            .await
            .unwrap()
    );
    let anime = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Anime Show".into(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".into()),
            series_type: SeriesType::Anime,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "888001".into())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let mk_ep = |n: i32| UpsertEpisodeInput {
        episode_number: n,
        tvdb_id: None,
        absolute_number: Some(n),
        scene_season_number: None,
        scene_episode_number: None,
        scene_absolute_number: None,
        title: Some(format!("Ep {n}")),
        overview: None,
        air_date: Some("2025-01-01".into()),
        air_timestamp: None,
        runtime_mins: Some(24),
    };
    rt.catalog
        .sync_seasons_and_episodes(
            anime.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".into()),
                overview: None,
                poster_url: None,
                air_date: None,
                episodes: vec![mk_ep(1)],
            }],
            None,
        )
        .await
        .unwrap();
    let vt_mon = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: anime.id,
            library_id: anime_lib.id,
            root_folder_id: anime_lib.root_folders[0].id,
            label: "Monitored".into(),
            folder_path: "Anime Show Mon".into(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::None,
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
    let vt_unmon = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: anime.id,
            library_id: anime_lib.id,
            root_folder_id: anime_lib.root_folders[0].id,
            label: "Unmonitored".into(),
            folder_path: "Anime Show Unmon".into(),
            quality_profile_id: None,
            monitored: false,
            monitor_preset: MonitorPreset::None,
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
    assert!(
        !rt.targets
            .is_excluded_any(MediaType::Series, None, Some(888001))
            .await
            .unwrap(),
        "Creating an Anime target must clear matching Series import exclusions"
    );

    // M-4: On subsequent sync with MonitorPreset::None + monitor_new_items=All,
    // monitored target monitors new non-special episodes while unmonitored target leaves them false.
    rt.catalog
        .sync_seasons_and_episodes(
            anime.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![mk_ep(1), mk_ep(2)],
                },
                UpsertSeasonInput {
                    season_number: 0,
                    name: Some("Specials".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![mk_ep(1)],
                },
            ],
            None,
        )
        .await
        .unwrap();
    let mon_after = rt.targets.get_target(vt_mon.summary.id).await.unwrap();
    assert!(
        mon_after
            .episodes
            .iter()
            .any(|e| e.season_number == 1 && e.episode_number == 2 && e.monitored)
    );
    assert!(
        mon_after
            .episodes
            .iter()
            .any(|e| e.season_number == 0 && e.episode_number == 1 && !e.monitored)
    );
    let unmon_after = rt.targets.get_target(vt_unmon.summary.id).await.unwrap();
    assert!(unmon_after.episodes.iter().all(|e| !e.monitored));
}

#[tokio::test]
async fn quick_add_media_default_label_precedence_with_routing_rules() {
    let (dir, rt) = test_runtime().await;
    let lib_root = dir.path().join("quick_add_movies");
    std::fs::create_dir_all(&lib_root).unwrap();

    let prof = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: Some("4K HDR".to_string()),
            name: "Ultra HD Living Room".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
                name: "Bluray-2160p".to_string(),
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

    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Main Movies Library".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(prof.id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: true,
            root_folders: vec![lib_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. Omitted label (Android payload) stamps profile.default_label.
    let res1 = rt
        .quick_add_media(marquee_core::QuickAddMediaInput {
            media_type: MediaType::Movie,
            title: "Blade Runner".to_string(),
            year: Some(1982),
            tmdb_id: Some(78),
            tvdb_id: None,
            imdb_id: None,
            overview: None,
            poster_url: None,
            backdrop_url: None,
            library_id: None,
            root_folder_id: None,
            folder_path: None,
            label: None,
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: None,
            monitor_new_items: None,
            series_type: None,
            episode_ordering: None,
            minimum_availability: None,
            use_season_folders: false,
            tag_ids: vec![],
            search_on_add: false,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(res1.target.summary.label, "4K HDR");

    // 2. Matched routing rule WITHOUT default_label: profile.default_label beats default_label_from_library.
    let rule = rt
        .routing
        .create_rule(marquee_core::CreateRoutingRuleInput {
            name: "Route 4K".to_string(),
            enabled: true,
            priority: Some(1),
            media_type: MediaType::Movie,
            conditions: marquee_domain::RoutingConditions {
                quality_profile_ids: vec![prof.id],
                ..Default::default()
            },
            target_library_id: lib.id,
            target_root_folder_id: lib.root_folders[0].id,
            default_label: None,
            auto_move_on_retag: false,
            relocate_on_import: false,
            import_conflict_policy: marquee_domain::ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: true,
        })
        .await
        .unwrap();
    let res2 = rt
        .quick_add_media(marquee_core::QuickAddMediaInput {
            media_type: MediaType::Movie,
            title: "Arrival".to_string(),
            year: Some(2016),
            tmdb_id: Some(329865),
            tvdb_id: None,
            imdb_id: None,
            overview: None,
            poster_url: None,
            backdrop_url: None,
            library_id: None,
            root_folder_id: None,
            folder_path: None,
            label: None,
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: None,
            monitor_new_items: None,
            series_type: None,
            episode_ordering: None,
            minimum_availability: None,
            use_season_folders: false,
            tag_ids: vec![],
            search_on_add: false,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(res2.target.summary.label, "4K HDR");

    // 3. Explicit routing rule default_label overrides profile.default_label.
    rt.routing
        .update_rule(
            rule.id,
            marquee_core::UpdateRoutingRuleInput {
                default_label: Some(Some("Theater Rule".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let res3 = rt
        .quick_add_media(marquee_core::QuickAddMediaInput {
            media_type: MediaType::Movie,
            title: "Interstellar".to_string(),
            year: Some(2014),
            tmdb_id: Some(157336),
            tvdb_id: None,
            imdb_id: None,
            overview: None,
            poster_url: None,
            backdrop_url: None,
            library_id: None,
            root_folder_id: None,
            folder_path: None,
            label: None,
            quality_profile_id: Some(prof.id),
            monitored: true,
            monitor_preset: None,
            monitor_new_items: None,
            series_type: None,
            episode_ordering: None,
            minimum_availability: None,
            use_season_folders: false,
            tag_ids: vec![],
            search_on_add: false,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(res3.target.summary.label, "Theater Rule");
}
