use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Duration as ChronoDuration, Utc};
use marquee_core::{
    AddImportExclusionInput, AnimeMappingQuery, AppRuntime, BulkUpdateTargetsInput, CoreError,
    CreateLibraryInput, CreateVersionTargetInput, MediaCatalogFilter, PreferredProtocol,
    SaveCustomFormatInput, SaveDelayProfileInput, SaveProfileSyncSourceInput,
    SaveQualityProfileInput, SaveReleaseProfileInput, TargetListFilter,
    UpdateQualityDefinitionInput, UpdateVersionTargetInput, UpsertAliasInput,
    UpsertCollectionInput, UpsertCollectionPartInput, UpsertEpisodeInput, UpsertMediaFileInput,
    UpsertMovieInput, UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::PageRequest;
use marquee_domain::quality::{
    FormatCondition, QualityTierConfig, ScoreContext, SimpleProfileConfig,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, JobState, MediaType, MinimumAvailability, MonitorPreset,
    ProfileMode, ScanProfileMode, SeriesType, SourceKind, VirtualMediaType,
};
use marquee_integrations::metadata::{
    AniListNextAiring, AnimeCourAiring, FribbEntry, XemEpisodeMapping,
};
use marquee_integrations::quality_sync::{
    QualitySyncResult, SyncedCustomFormat, SyncedQualityProfile,
};
use tempfile::TempDir;

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime("phase_3a_test.sqlite").await
}

#[tokio::test]
async fn quality_service_crud_cache_invalidation_presets_and_sync_persistence() {
    let (_dir, rt) = test_runtime().await;

    // 1. Seeded quality definitions & size limit presets
    let defs = rt.quality.list_quality_definitions().await.unwrap();
    assert_eq!(defs.len(), 16);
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
            name: "Simple 4K HDR".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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
            preferred_protocol: PreferredProtocol::Usenet,
            usenet_delay_mins: 60,
            torrent_delay_mins: 180,
            fallback_protocol_delay_mins: 30,
            min_usenet_age_mins: 0,
            bypass_if_highest_quality: true,
            bypass_if_above_cf_score: Some(1000),
            tag_ids: vec![t_anime.id],
        })
        .await
        .unwrap();
    assert!(promoted_dp.is_default);
    let old_dp_reloaded = rt.quality.get_delay_profile(default_dp.id).await.unwrap();
    assert!(!old_dp_reloaded.is_default);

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
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 500,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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

    let apply2 = rt
        .quality
        .apply_sync_bundle(Some(src.id), &bundle)
        .await
        .unwrap();
    assert_eq!(apply2.custom_formats_upserted, 1);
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
async fn catalog_service_upserts_collections_fribb_and_episode_sync() {
    let (_dir, rt) = test_runtime().await;

    // 1. Idempotent movie upsert + conflict detection on colliding external IDs
    let m1 = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix".to_string(),
            year: Some(1999),
            overview: Some("Welcome to the real world.".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(136),
            content_rating: Some("R".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some("1999-03-31".to_string()),
            digital_release_date: None,
            physical_release_date: Some("1999-09-21".to_string()),
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "603".to_string()),
                (ExternalIdProvider::Imdb, "tt0133093".to_string()),
            ],
            aliases: vec![UpsertAliasInput {
                alias: "Matrix 1".to_string(),
                language: Some("en".to_string()),
                source: "tmdb".to_string(),
            }],
            genres: vec!["Action".to_string(), "Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    assert_eq!(m1.sort_title, "matrix");
    assert_eq!(m1.genres.len(), 2);

    let m1_again = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix".to_string(),
            year: Some(1999),
            overview: Some("Updated overview".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(136),
            content_rating: Some("R".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: Some("1999-03-31".to_string()),
            digital_release_date: Some("1999-09-01".to_string()),
            physical_release_date: Some("1999-09-21".to_string()),
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "603".to_string())],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();
    assert_eq!(m1_again.id, m1.id);
    assert_eq!(m1_again.genres.len(), 1);

    let m2 = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix Reloaded".to_string(),
            year: Some(2003),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(138),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "604".to_string())],
            aliases: vec![],
            genres: vec!["Action".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();

    // Conflicting external IDs resolving to m1 & m2 -> Conflict
    let clash = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Clash".to_string(),
            year: Some(2000),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "603".to_string()),
                (ExternalIdProvider::Imdb, "tt9999999".to_string()),
            ],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await;
    assert!(clash.is_ok());
    let two_items_clash = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Double Clash".to_string(),
            year: Some(2000),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![
                (ExternalIdProvider::Imdb, "tt9999999".to_string()),
                (ExternalIdProvider::TmdbMovie, "604".to_string()),
            ],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await;
    assert!(matches!(two_items_clash, Err(CoreError::Conflict(_))));
    assert!(rt
        .catalog
        .find_by_external_id(ExternalIdProvider::TmdbMovie, "604")
        .await
        .unwrap()
        .is_some_and(|x| x.id == m2.id));

    // 2. Collection upsert auto-links existing movies & search filters
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 2344,
            title: "The Matrix Collection".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![
                UpsertCollectionPartInput {
                    tmdb_movie_id: 603,
                    title: "The Matrix".to_string(),
                    year: Some(1999),
                    poster_url: None,
                    release_date: Some("1999-03-31".to_string()),
                },
                UpsertCollectionPartInput {
                    tmdb_movie_id: 605,
                    title: "The Matrix Revolutions".to_string(),
                    year: Some(2003),
                    poster_url: None,
                    release_date: Some("2003-11-05".to_string()),
                },
            ],
        })
        .await
        .unwrap();
    assert_eq!(col.summary.part_count, 2);
    assert_eq!(col.summary.available_count, 1);
    assert_eq!(col.summary.owned_count, 0);
    assert_eq!(col.summary.missing_count, 1);
    assert_eq!(col.summary.parts.len(), 2);
    assert!(!col.summary.parts[0].has_file);
    assert!(!col.summary.parts[1].excluded);
    // m1 is now linked to the collection, so it should no longer appear as unlinked
    let unlinked = rt.catalog.list_unlinked_movie_tmdb_ids().await.unwrap();
    assert!(!unlinked.contains(&603));

    let alias_hit = rt
        .catalog
        .list_items(
            MediaCatalogFilter {
                search: Some("matrix 1".to_string()),
                collection_id: Some(col.summary.id),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(alias_hit.items.len(), 1);
    assert_eq!(alias_hit.items[0].id, m1.id);

    // 3. Series + seasons/episodes sync preserving PKs & anime correlation
    let frieren = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Frieren: Beyond Journey's End".to_string(),
            year: Some(2023),
            overview: None,
            status: Some("ended".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Anime,
            broadcast_type: Some("Scripted".to_string()),
            network_name: Some("NTV".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "424536".to_string())],
            aliases: vec![UpsertAliasInput {
                alias: "Sousou no Frieren".to_string(),
                language: Some("ja".to_string()),
                source: "anilist".to_string(),
            }],
            genres: vec!["Fantasy".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(
            frieren.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2023-09-29".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("The Journey's End".to_string()),
                    overview: None,
                    air_date: Some("2023-09-29".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(24),
                }],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let ep_id_before = rt.catalog.get_item(frieren.id).await.unwrap().seasons[0].episodes[0].id;

    rt.catalog
        .sync_seasons_and_episodes(
            frieren.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1 Renamed".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2023-09-29".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: None,
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some("The Journey's End".to_string()),
                    overview: None,
                    air_date: Some("2023-09-29".to_string()),
                    air_timestamp: None,
                    runtime_mins: Some(25),
                }],
            }],
            Some(&rt.quality),
        )
        .await
        .unwrap();
    let ep_id_after = rt.catalog.get_item(frieren.id).await.unwrap().seasons[0].episodes[0].id;
    assert_eq!(ep_id_before, ep_id_after);

    let corr_updates = rt
        .catalog
        .apply_anime_episode_correlation(
            frieren.id,
            &[XemEpisodeMapping {
                tvdb_season: Some(1),
                tvdb_episode: Some(1),
                tvdb_absolute: Some(1),
                scene_season: Some(1),
                scene_episode: Some(1),
                scene_absolute: Some(1),
                anidb_season: Some(1),
                anidb_episode: Some(1),
                anidb_absolute: Some(1),
            }],
            &[AnimeCourAiring {
                anilist_id: 154587,
                season_tmdb: None,
                season_tvdb: None,
                next_airing: Some(AniListNextAiring {
                    episode: 1,
                    airing_at: 1_695_996_000,
                }),
            }],
        )
        .await
        .unwrap();
    assert_eq!(corr_updates, 1);
    let ep_corr = &rt.catalog.get_item(frieren.id).await.unwrap().seasons[0].episodes[0];
    assert_eq!(ep_corr.absolute_number, Some(1));
    assert!(ep_corr.air_timestamp.is_some());

    // 4. Fribb replacement & multi-ID lookup
    let fribb_n = rt
        .catalog
        .replace_fribb_mappings(&[FribbEntry {
            id: "fribb:al:154587".to_string(),
            anilist_id: Some(154587),
            anidb_id: Some(17617),
            mal_id: Some(52991),
            tmdb_id: Some(209867),
            tvdb_id: Some(424536),
            imdb_id: Some("tt22248376".to_string()),
            media_type: "tv".to_string(),
            season_tmdb: Some(1),
            season_tvdb: Some(1),
        }])
        .await
        .unwrap();
    assert_eq!(fribb_n, 1);
    let mapped = rt
        .catalog
        .lookup_anime_mappings(AnimeMappingQuery {
            tvdb_id: Some(424536),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(mapped.len(), 1);
    assert_eq!(mapped[0].anilist_id, Some(154587));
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

    let tag_4k = rt.tags.create("4k").await.unwrap();
    let tag_lib = rt.tags.create("default-tag").await.unwrap();

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(qp.id),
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
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: true,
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
            edition: Some("IMAX".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![tag_4k.id],
            inherit_library_defaults: false,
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
            label: None,
            monitored: Some(true),
            quality_profile_id: None,
            root_folder_id: None,
            minimum_availability: None,
            add_tag_ids: vec![tag_4k.id],
            remove_tag_ids: vec![],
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
                tmdb_id: 329865,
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
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Series".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(qp.id),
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
            name: "Bad Cutoff".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Remux-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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
            name: "Switchable Profile".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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
async fn catalog_like_escaping_collection_validation_and_target_path_confinement() {
    let (_dir, rt) = test_runtime().await;
    let switched = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            name: "Cutoff Profile".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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

    // 5. Catalog LIKE escaping, MonitorPreset::Future same-day date, upsert_series conflict, collection clearing
    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Mov H".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(switched.id),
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
            root_folders: vec!["/media/mov-h".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV H".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(switched.id),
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

    let pct_movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "100% Pure".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(95),
            content_rating: None,
            original_language: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991001".to_string())],
            aliases: vec![],
            genres: vec![],
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            synced_now: false,
        })
        .await
        .unwrap();
    let normal_movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Other Film".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(95),
            content_rating: None,
            original_language: None,
            collection_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "991002".to_string())],
            aliases: vec![],
            genres: vec![],
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            synced_now: false,
        })
        .await
        .unwrap();
    let like_search = rt
        .catalog
        .list_items(
            MediaCatalogFilter {
                search: Some("%".to_string()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(like_search.items.len(), 1);
    assert_eq!(like_search.items[0].id, pct_movie.id);

    // Collection stale cleanup & update_collection library validation
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 778899,
            title: "Duo".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![
                UpsertCollectionPartInput {
                    tmdb_movie_id: 991001,
                    title: "100% Pure".to_string(),
                    year: Some(2024),
                    poster_url: None,
                    release_date: None,
                },
                UpsertCollectionPartInput {
                    tmdb_movie_id: 991002,
                    title: "Other Film".to_string(),
                    year: Some(2024),
                    poster_url: None,
                    release_date: None,
                },
            ],
        })
        .await
        .unwrap();
    let _ = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 778899,
            title: "Solo".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 991001,
                title: "100% Pure".to_string(),
                year: Some(2024),
                poster_url: None,
                release_date: None,
            }],
        })
        .await
        .unwrap();
    let removed_from_col = rt.catalog.get_item(normal_movie.id).await.unwrap();
    assert!(removed_from_col.collection_id.is_none());

    let bad_col_lib = rt
        .catalog
        .update_collection(
            col.summary.id,
            marquee_core::UpdateCollectionInput {
                library_id: Some(Some(tv_lib.id)),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(bad_col_lib, Err(CoreError::Validation { .. })));

    // Target path validation & root folder containment & delete_profile cutoff recompute
    let escaped_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: pct_movie.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "BadRoot".to_string(),
            folder_path: "/etc/outside".to_string(),
            quality_profile_id: Some(switched.id),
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
        .await;
    assert!(matches!(escaped_target, Err(CoreError::Validation { .. })));

    let valid_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: pct_movie.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "/media/mov-h/100 Pure (2024)".to_string(),
            quality_profile_id: Some(switched.id),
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

    // Reject C: drive relative_path & upsert low-tier file (WEBDL-720p < Bluray-1080p cutoff)
    let colon_title_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: pct_movie.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Colon Title".to_string(),
            folder_path: "Spider-Man: No Way Home (2021)".to_string(),
            quality_profile_id: Some(switched.id),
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
        .await;
    assert!(colon_title_vt.is_ok(), "movie titles with colons should not be rejected as drive prefixes");

    let drive_rel_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: pct_movie.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "BadDrive".to_string(),
            folder_path: "C:Spider-Man (2021)".to_string(),
            quality_profile_id: Some(switched.id),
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
        .await;
    assert!(matches!(drive_rel_vt, Err(CoreError::Validation { .. })));
    let bad_rel = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: valid_vt.summary.id,
            relative_path: "C:movie.mkv".to_string(),
            size_bytes: 1_000_000,
            part_number: None,
            resolution: Some("720p".to_string()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: Some("WEBDL-720p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await;
    assert!(matches!(bad_rel, Err(CoreError::Validation { .. })));

    let _added_file = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: valid_vt.summary.id,
            relative_path: "100.Pure.2024.720p.mkv".to_string(),
            size_bytes: 1_000_000,
            part_number: None,
            resolution: Some("720p".to_string()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: Some("WEBDL-720p".to_string()),
            custom_format_score: Some(0),
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();
    assert!(!rt.targets.get_target(valid_vt.summary.id).await.unwrap().summary.cutoff_met);

    // Deleting quality profile recomputes target cutoff_met -> true when file exists
    rt.quality.delete_profile(switched.id).await.unwrap();
    assert!(rt.targets.get_target(valid_vt.summary.id).await.unwrap().summary.cutoff_met);
    assert!(
        rt.targets
            .get_target(valid_vt.summary.id)
            .await
            .unwrap()
            .summary
            .quality_profile_id
            .is_none()
    );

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
            name: "Show Sync Cutoff".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 100,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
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
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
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
async fn refresh_metadata_sets_last_sync_populates_network_preserves_anime_correlation_and_propagates_errors() {
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::{TmdbClient, TmdbPreferences};
    use secrecy::SecretString;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime().await;
    let server = MockServer::start().await;

    let anime = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Frieren".to_string(),
            year: Some(2023),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Anime,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::Absolute,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    assert!(anime.last_metadata_sync_at.is_none());

    let air_ts = Utc::now();
    rt.catalog
        .sync_seasons_and_episodes(
            anime.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2023-09-29".to_string()),
                episodes: vec![UpsertEpisodeInput {
                    episode_number: 1,
                    absolute_number: Some(1),
                    scene_season_number: Some(1),
                    scene_episode_number: Some(1),
                    scene_absolute_number: Some(1),
                    title: Some("Old Title".to_string()),
                    overview: None,
                    air_date: Some("2023-09-29".to_string()),
                    air_timestamp: Some(air_ts),
                    runtime_mins: Some(24),
                }],
            }],
            None,
        )
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/tv/209867"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 209867,
            "name": "Frieren: Beyond Journey's End",
            "first_air_date": "2023-09-29",
            "overview": "After a ten-year quest...",
            "status": "Returning Series",
            "original_language": "ja",
            "episode_run_time": [24],
            "genres": [{"name": "Animation"}],
            "networks": [{"name": "Nippon TV"}],
            "external_ids": {"tvdb_id": 424536, "imdb_id": "tt22248376"},
            "content_ratings": {"results": []},
            "seasons": [{"season_number": 1, "name": "Season 1", "air_date": "2023-09-29"}]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/tv/209867/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "episodes": [{
                "season_number": 1,
                "episode_number": 1,
                "name": "The Journey's End",
                "overview": "Updated overview",
                "air_date": "2023-09-29",
                "runtime": 25
            }]
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let refreshed = rt
        .catalog
        .refresh_metadata_with_tmdb(anime.id, &tmdb, None)
        .await
        .unwrap();

    assert!(refreshed.last_metadata_sync_at.is_some());
    assert_eq!(
        refreshed.series_details.as_ref().and_then(|s| s.network_name.as_deref()),
        Some("Nippon TV")
    );
    assert_eq!(
        refreshed.series_details.as_ref().map(|s| s.episode_ordering),
        Some(EpisodeOrdering::Absolute),
        "refresh must preserve existing episode_ordering"
    );
    let ep1 = &refreshed.seasons[0].episodes[0];
    assert_eq!(ep1.title.as_deref(), Some("The Journey's End"));
    assert_eq!(ep1.absolute_number, Some(1), "absolute_number must be preserved");
    assert_eq!(ep1.scene_season_number, Some(1), "scene_season_number must be preserved");
    assert_eq!(ep1.scene_episode_number, Some(1), "scene_episode_number must be preserved");
    assert_eq!(ep1.scene_absolute_number, Some(1), "scene_absolute_number must be preserved");
    assert!(ep1.air_timestamp.is_some(), "air_timestamp must be preserved");

    // Season fetch error must propagate instead of silently returning 0 episodes
    let failing_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tv/209867"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 209867,
            "name": "Frieren",
            "seasons": [{"season_number": 1, "name": "Season 1"}]
        })))
        .mount(&failing_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/209867/season/1"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&failing_server)
        .await;

    let failing_tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        failing_server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let err = rt
        .catalog
        .refresh_metadata_with_tmdb(anime.id, &failing_tmdb, None)
        .await
        .expect_err("season fetch failure should propagate as error");
    assert!(matches!(err, CoreError::External(_)));
}

#[tokio::test]
async fn rematch_clears_stale_seasons_episodes_external_ids_and_movie_collection() {
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::{TmdbClient, TmdbPreferences};
    use secrecy::SecretString;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime().await;
    let server = MockServer::start().await;

    // 1. Series with 2 seasons and stale AniList/TVDB/IMDb external IDs
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Wrong Show".to_string(),
            year: Some(2010),
            overview: None,
            status: Some("ended".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Anime,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbTv, "1001".to_string()),
                (ExternalIdProvider::Anilist, "99999".to_string()),
                (ExternalIdProvider::Imdb, "tt0001001".to_string()),
            ],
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
                    name: Some("Old S1".to_string()),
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
                            title: Some("Old E1".to_string()),
                            overview: None,
                            air_date: None,
                            air_timestamp: None,
                            runtime_mins: None,
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            absolute_number: Some(2),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Old E2".to_string()),
                            overview: None,
                            air_date: None,
                            air_timestamp: None,
                            runtime_mins: None,
                        },
                    ],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Old S2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: Some(3),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Old S2E1".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: None,
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/tv/2002"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 2002,
            "name": "Right Show",
            "first_air_date": "2024-01-01",
            "status": "Returning Series",
            "external_ids": {},
            "content_ratings": {"results": []},
            "seasons": [{"season_number": 1, "name": "Season 1"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tv/2002/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "episodes": [{
                "season_number": 1,
                "episode_number": 1,
                "name": "New Pilot"
            }]
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let rematched_show = rt
        .catalog
        .refresh_metadata_with_tmdb(show.id, &tmdb, Some(2002))
        .await
        .unwrap();

    assert_eq!(rematched_show.title, "Right Show");
    assert_eq!(rematched_show.seasons.len(), 1, "stale Season 2 must be removed");
    assert_eq!(
        rematched_show.seasons[0].episodes.len(),
        1,
        "stale S1E2 must be removed"
    );
    assert_eq!(
        rematched_show.seasons[0].episodes[0].title.as_deref(),
        Some("New Pilot")
    );
    assert_eq!(
        rematched_show.seasons[0].episodes[0].absolute_number, None,
        "old show absolute_number must not leak into rematched show"
    );
    assert_eq!(rematched_show.external_ids.len(), 1);
    assert_eq!(rematched_show.external_ids[0].provider, ExternalIdProvider::TmdbTv);
    assert_eq!(rematched_show.external_ids[0].external_id, "2002");

    // 2. Movie rematch clears stale collection_id and stale IMDb ID
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 55501,
            title: "Old Franchise".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![],
        })
        .await
        .unwrap();
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Wrong Movie".to_string(),
            year: Some(2005),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: Some(col.summary.id),
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "3001".to_string()),
                (ExternalIdProvider::Imdb, "tt0003001".to_string()),
            ],
            aliases: vec![],
            genres: vec![],
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            synced_now: false,
        })
        .await
        .unwrap();
    assert_eq!(movie.collection_id, Some(col.summary.id));

    Mock::given(method("GET"))
        .and(path("/movie/4002"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 4002,
            "title": "Standalone Right Movie",
            "release_date": "2024-06-01",
            "status": "Released",
            "external_ids": {},
            "release_dates": {"results": []},
            "genres": []
        })))
        .mount(&server)
        .await;

    let rematched_movie = rt
        .catalog
        .refresh_metadata_with_tmdb(movie.id, &tmdb, Some(4002))
        .await
        .unwrap();

    assert_eq!(rematched_movie.title, "Standalone Right Movie");
    assert_eq!(
        rematched_movie.collection_id, None,
        "stale collection_id must be cleared on movie rematch"
    );
    assert_eq!(rematched_movie.external_ids.len(), 1);
    assert_eq!(rematched_movie.external_ids[0].provider, ExternalIdProvider::TmdbMovie);
    assert_eq!(rematched_movie.external_ids[0].external_id, "4002");
}

#[tokio::test]
async fn update_media_item_edits_unmatched_item_in_place_and_update_target_applies_monitor_preset() {
    let (_dir, rt) = test_runtime().await;

    // 1. Unmatched movie (no external IDs, last_metadata_sync_at = None)
    let unmatched = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Unmatched Film".to_string(),
            year: Some(2020),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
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
    assert!(unmatched.last_metadata_sync_at.is_none());

    let edited = rt
        .catalog
        .update_media_item(
            unmatched.id,
            marquee_core::UpdateMediaItemInput {
                title: Some("Edited Unmatched Film".to_string()),
                year: Some(Some(2021)),
                overview: Some(Some("Manual edit".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.id, unmatched.id);
    assert_eq!(edited.title, "Edited Unmatched Film");
    assert_eq!(edited.year, Some(2021));
    assert!(
        edited.last_metadata_sync_at.is_none(),
        "manual edit must not overwrite last_metadata_sync_at"
    );
    let listed = rt
        .catalog
        .list_items(MediaCatalogFilter::default(), PageRequest::default())
        .await
        .unwrap();
    assert_eq!(listed.total, 1, "editing unmatched item must not create duplicate");

    // 2. Changing monitor_preset in update_target applies preset to version_target_episodes
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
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
            root_folders: vec!["/media/tv".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Preset Show".to_string(),
            year: Some(2024),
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
            external_ids: vec![(ExternalIdProvider::TmdbTv, "556677".to_string())],
            aliases: vec![],
            genres: vec![],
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
                air_date: Some("2024-01-01".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Pilot".to_string()),
                        overview: None,
                        air_date: Some("2024-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Second".to_string()),
                        overview: None,
                        air_date: Some("2024-01-08".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();

    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Preset Show (2024)".to_string(),
            quality_profile_id: None,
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
    assert!(vt.episodes.iter().all(|e| e.monitored));

    let updated = rt
        .targets
        .update_target(
            vt.summary.id,
            UpdateVersionTargetInput {
                monitor_preset: Some(MonitorPreset::Pilot),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ep1 = updated.episodes.iter().find(|e| e.episode_number == 1).unwrap();
    let ep2 = updated.episodes.iter().find(|e| e.episode_number == 2).unwrap();
    assert!(ep1.monitored, "Pilot episode should remain monitored");
    assert!(!ep2.monitored, "Non-pilot episode should be unmonitored after update_target");

    // 3. assign_file_episodes allows unlinking with empty episode_ids and updates rollups
    let f = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: vt.summary.id,
            relative_path: "Season 01/Preset Show - S01E01.mkv".to_string(),
            size_bytes: 500_000,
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
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: None,
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![ep1.episode_id],
        })
        .await
        .unwrap();
    let with_ep = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert!(with_ep.episodes.iter().find(|e| e.episode_id == ep1.episode_id).unwrap().has_file);

    rt.catalog.assign_file_episodes(f.id, vec![]).await.unwrap();
    let unlinked = rt.targets.get_target(vt.summary.id).await.unwrap();
    assert!(
        !unlinked.episodes.iter().find(|e| e.episode_id == ep1.episode_id).unwrap().has_file,
        "unlinking file via empty episode_ids must clear episode has_file rollup"
    );
    assert!(unlinked.files[0].episode_ids.is_empty());

    // 4. set_episode_monitoring and apply_monitor_preset backfill missing version_target_episodes rows
    use marquee_db::entities::version_target_episodes;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    rt.db
        .write_tx(|tx| {
            let tid = vt.summary.id.as_i64();
            let ep2_id = ep2.episode_id.as_i64();
            Box::pin(async move {
                version_target_episodes::Entity::delete_many()
                    .filter(version_target_episodes::Column::VersionTargetId.eq(tid))
                    .filter(version_target_episodes::Column::EpisodeId.eq(ep2_id))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let after_toggle = rt
        .targets
        .set_episode_monitoring(vt.summary.id, &[ep2.episode_id], true)
        .await
        .unwrap();
    assert!(
        after_toggle
            .episodes
            .iter()
            .find(|e| e.episode_id == ep2.episode_id)
            .is_some_and(|e| e.monitored),
        "set_episode_monitoring must backfill missing version_target_episodes row on an already-monitored target"
    );

    rt.db
        .write_tx(|tx| {
            let tid = vt.summary.id.as_i64();
            let ep2_id = ep2.episode_id.as_i64();
            Box::pin(async move {
                version_target_episodes::Entity::delete_many()
                    .filter(version_target_episodes::Column::VersionTargetId.eq(tid))
                    .filter(version_target_episodes::Column::EpisodeId.eq(ep2_id))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    let after_preset = rt
        .targets
        .apply_monitor_preset(vt.summary.id, MonitorPreset::All)
        .await
        .unwrap();
    assert!(
        after_preset
            .episodes
            .iter()
            .find(|e| e.episode_id == ep2.episode_id)
            .is_some_and(|e| e.monitored),
        "apply_monitor_preset must backfill missing version_target_episodes row"
    );
}

#[tokio::test]
async fn mdr_alias_replacement_collection_name_and_extended_media_edit() {
    use marquee_core::catalog::{UpdateMediaItemInput, UpsertAliasInput};
    let (_tmp, rt) = test_runtime().await;

    // 1. MDR-016: collection_name is populated on MediaItemDetail
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 726871,
            title: "Dune Collection".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![],
        })
        .await
        .unwrap();

    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(155),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: Some(col.summary.id),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "438631".to_string())],
            aliases: vec![
                UpsertAliasInput {
                    alias: "Dune: Part One".to_string(),
                    source: "manual".to_string(),
                    language: None,
                },
                UpsertAliasInput {
                    alias: "Old Alias".to_string(),
                    source: "manual".to_string(),
                    language: None,
                },
            ],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    assert_eq!(movie.collection_name.as_deref(), Some("Dune Collection"));

    // 2. MDR-001: update_media_item replaces aliases (removes "Old Alias", deduplicates, trims)
    let updated_movie = rt
        .catalog
        .update_media_item(
            movie.id,
            UpdateMediaItemInput {
                aliases: Some(vec![
                    UpsertAliasInput {
                        alias: " Dune Part 1 ".to_string(),
                        source: "manual".to_string(),
                        language: None,
                    },
                    UpsertAliasInput {
                        alias: "Dune Part 1".to_string(),
                        source: "manual".to_string(),
                        language: None,
                    },
                    UpsertAliasInput {
                        alias: "".to_string(),
                        source: "manual".to_string(),
                        language: None,
                    },
                ]),
                genres: Some(vec!["Sci-Fi".to_string(), "Adventure".to_string()]),
                content_rating: Some(Some("PG-13".to_string())),
                runtime_mins: Some(Some(156)),
                original_language: Some(Some("en".to_string())),
                poster_url: Some(Some("https://image.tmdb.org/t/p/w500/dune.jpg".to_string())),
                backdrop_url: Some(Some("https://image.tmdb.org/t/p/w1280/dune-bg.jpg".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let alias_names: Vec<&str> = updated_movie.aliases.iter().map(|a| a.alias.as_str()).collect();
    let genre_names: Vec<&str> = updated_movie.genres.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(alias_names, vec!["Dune Part 1"]);
    assert_eq!(genre_names, vec!["Adventure", "Sci-Fi"]);
    assert_eq!(updated_movie.runtime_mins, Some(156));
    assert_eq!(
        updated_movie.poster_url.as_deref(),
        Some("https://image.tmdb.org/t/p/w500/dune.jpg")
    );

    // Clearing aliases via Some(vec![]) removes all aliases
    let cleared = rt
        .catalog
        .update_media_item(
            movie.id,
            UpdateMediaItemInput {
                aliases: Some(vec![]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(cleared.aliases.is_empty());

    // 3. Spec Gap #6: series <-> anime media_type reclassification & tmdb_episode_group_id
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Frieren".to_string(),
            year: Some(2023),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
            aliases: vec![],
            genres: vec!["Animation".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();

    let as_anime = rt
        .catalog
        .update_media_item(
            show.id,
            UpdateMediaItemInput {
                media_type: Some(MediaType::Anime),
                tmdb_episode_group_id: Some(Some("651234abcd".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(as_anime.media_type, MediaType::Anime);
    assert_eq!(
        as_anime
            .series_details
            .as_ref()
            .and_then(|d| d.tmdb_episode_group_id.as_deref()),
        Some("651234abcd")
    );

    // Movie -> Series reclassification must be rejected
    let invalid = rt
        .catalog
        .update_media_item(
            movie.id,
            UpdateMediaItemInput {
                media_type: Some(MediaType::Series),
                ..Default::default()
            },
        )
        .await;
    assert!(invalid.is_err());
}

#[tokio::test]
async fn catalog_audit_hardening_validation_genres_unmatched_and_backfill() {
    use marquee_db::entities::version_target_episodes;
    use marquee_domain::QualityProfileId;
    use marquee_integrations::metadata::FribbEntry;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let (_dir, rt) = test_runtime().await;

    let mov_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Audit".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
            root_folders: vec!["/media/mov-audit".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV Audit".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::Existing,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/media/tv-audit".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // 1. CJK title within 255 characters (>255 UTF-8 bytes) succeeds; negative runtime rejected.
    let cjk_title = "進".repeat(100);
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: cjk_title.clone(),
            year: Some(2024),
            overview: Some("  Trimmed overview  ".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("ja".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: false,
        })
        .await
        .unwrap();
    assert_eq!(movie.title, cjk_title);
    assert_eq!(movie.overview.as_deref(), Some("Trimmed overview"));

    let neg_runtime = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Bad Runtime".to_string(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(-5),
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
        .await;
    assert!(matches!(neg_runtime, Err(CoreError::Validation { .. })));

    // 2. Case-insensitive genre dedup across upsert and update_media_item.
    let updated_movie = rt
        .catalog
        .update_media_item(
            movie.id,
            marquee_core::UpdateMediaItemInput {
                genres: Some(vec![
                    "sci-fi".to_string(),
                    "SCI-FI".to_string(),
                    "Drama".to_string(),
                ]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let genre_names: Vec<&str> = updated_movie.genres.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(genre_names, vec!["Drama", "Sci-Fi"]);
    let all_genres = rt.catalog.list_genres().await.unwrap();
    assert_eq!(
        all_genres.len(),
        2,
        "case-variant genre must reuse existing row instead of duplicating"
    );

    // 3. assign_file_episodes must reject files belonging to a movie.
    let movie_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: mov_lib.id,
            root_folder_id: mov_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Audit Movie (2024)".to_string(),
            quality_profile_id: None,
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
    let movie_file = rt
        .targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: movie_vt.summary.id,
            relative_path: "Audit Movie (2024).mkv".to_string(),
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
            custom_format_score: None,
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();
    let assign_movie_err = rt.catalog.assign_file_episodes(movie_file.id, vec![]).await;
    assert!(
        matches!(assign_movie_err, Err(CoreError::Validation { .. })),
        "assign_file_episodes must reject movie files"
    );

    // 4. Series: broadcast_type capped at 32 chars, media_type flip blocked while target in series lib.
    let show = rt
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Audit Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(30),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "818181".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let updated_show = rt
        .catalog
        .update_media_item(
            show.id,
            marquee_core::UpdateMediaItemInput {
                broadcast_type: Some(Some("B".repeat(50))),
                original_language: Some(Some("L".repeat(40))),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        updated_show
            .series_details
            .as_ref()
            .and_then(|s| s.broadcast_type.as_deref())
            .map(str::len),
        Some(32),
        "broadcast_type must be capped at 32 chars to match schema"
    );
    assert_eq!(
        updated_show.original_language.as_deref().map(str::len),
        Some(32),
        "original_language must be capped at 32 chars to match schema"
    );

    let show_vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: show.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Audit Show (2025)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::Existing,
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

    let flip_conflict = rt
        .catalog
        .update_media_item(
            show.id,
            marquee_core::UpdateMediaItemInput {
                media_type: Some(MediaType::Anime),
                ..Default::default()
            },
        )
        .await;
    assert!(
        matches!(flip_conflict, Err(CoreError::Conflict(_))),
        "update_media_item must reject media_type flip while target belongs to a series library"
    );

    // 5. sync_seasons_and_episodes coalesces duplicate season inputs and respects has_file on backfill.
    let sync1 = rt
        .catalog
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
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2025-01-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(30),
                    }],
                },
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1 Updated".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 2,
                        absolute_number: None,
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some("2025-01-08".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(30),
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();
    assert_eq!(sync1.seasons_upserted, 1);
    assert_eq!(sync1.episodes_upserted, 2);

    let show_detail = rt.catalog.get_item(show.id).await.unwrap();
    let ep1_id = show_detail.seasons[0].episodes[0].id;
    assert_eq!(show_detail.seasons[0].name.as_deref(), Some("Season 1 Updated"));

    // Link a file to ep1, plus add an unlinked series file for unmatched parity check.
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: show_vt.summary.id,
            relative_path: "Season 01/Audit Show - S01E01.mkv".to_string(),
            size_bytes: 250_000,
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
            quality_tier: Some("WEBDL-1080p".to_string()),
            custom_format_score: None,
            edition: None,
            original_filename: None,
            media_info_json: None,
            episode_ids: vec![ep1_id],
        })
        .await
        .unwrap();
    rt.targets
        .upsert_media_file(UpsertMediaFileInput {
            version_target_id: show_vt.summary.id,
            relative_path: "Season 01/Audit Show - Unlinked.mkv".to_string(),
            size_bytes: 120_000,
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
            media_info_json: None,
            episode_ids: vec![],
        })
        .await
        .unwrap();

    // Delete vte row for ep1, then re-sync: MonitorPreset::Existing must see has_file=true!
    rt.db
        .write_tx(|tx| {
            let tid = show_vt.summary.id.as_i64();
            let eid = ep1_id.as_i64();
            Box::pin(async move {
                version_target_episodes::Entity::delete_many()
                    .filter(version_target_episodes::Column::VersionTargetId.eq(tid))
                    .filter(version_target_episodes::Column::EpisodeId.eq(eid))
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.catalog
        .sync_seasons_and_episodes(show.id, vec![], None)
        .await
        .unwrap();
    let after_backfill = rt.targets.get_target(show_vt.summary.id).await.unwrap();
    let ep1_vte = after_backfill
        .episodes
        .iter()
        .find(|e| e.episode_id == ep1_id)
        .unwrap();
    assert!(
        ep1_vte.monitored && ep1_vte.has_file,
        "backfilled vte under MonitorPreset::Existing must respect linked media_file_episodes"
    );

    // 6. list_unmatched and count_unmatched parity (movie is unmatched item; 1 unlinked series file).
    let unmatched_all = rt.catalog.list_unmatched(None).await.unwrap();
    let count_all = rt.catalog.count_unmatched(None).await.unwrap();
    assert_eq!(unmatched_all.unmatched_items.len(), 1);
    assert_eq!(unmatched_all.unmatched_items[0].id, movie.id);
    assert_eq!(unmatched_all.unmatched_files.len(), 1);
    assert_eq!(
        unmatched_all.unmatched_files[0].relative_path,
        "Season 01/Audit Show - Unlinked.mkv"
    );
    assert_eq!(count_all.unmatched_items_count, 1);
    assert_eq!(count_all.unmatched_files_count, 1);
    assert_eq!(count_all.total_count, unmatched_all.total_count);

    let tv_unmatched = rt.catalog.list_unmatched(Some(tv_lib.id)).await.unwrap();
    let tv_count = rt.catalog.count_unmatched(Some(tv_lib.id)).await.unwrap();
    assert_eq!(tv_unmatched.unmatched_items.len(), 0);
    assert_eq!(tv_unmatched.unmatched_files.len(), 1);
    assert_eq!(tv_count.total_count, 1);

    // 7. update_collection validates quality_profile_id upfront with field-specific error.
    let col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 909091,
            title: "Audit Col".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![],
        })
        .await
        .unwrap();
    let bad_qp = rt
        .catalog
        .update_collection(
            col.summary.id,
            marquee_core::UpdateCollectionInput {
                quality_profile_id: Some(Some(QualityProfileId::new(999_999))),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(
        bad_qp,
        Err(CoreError::Validation {
            field: Some(ref f),
            ..
        }) if f == "quality_profile_id"
    ));

    // 8. Atomic replace_fribb_mappings replaces old rows cleanly.
    let c1 = rt
        .catalog
        .replace_fribb_mappings(&[FribbEntry {
            id: "fribb:al:111".to_string(),
            anilist_id: Some(111),
            anidb_id: Some(222),
            mal_id: Some(333),
            tmdb_id: Some(444),
            tvdb_id: None,
            imdb_id: Some(" tt0000111 ".to_string()),
            media_type: "  TV  ".to_string(),
            season_tmdb: Some(1),
            season_tvdb: None,
        }])
        .await
        .unwrap();
    assert_eq!(c1, 1);
    let c2 = rt
        .catalog
        .replace_fribb_mappings(&[FribbEntry {
            id: "fribb:al:555".to_string(),
            anilist_id: Some(555),
            anidb_id: None,
            mal_id: None,
            tmdb_id: Some(666),
            tvdb_id: None,
            imdb_id: None,
            media_type: "  MOVIE ".to_string(),
            season_tmdb: None,
            season_tvdb: None,
        }])
        .await
        .unwrap();
    assert_eq!(c2, 1);
    let old_lookup = rt
        .catalog
        .lookup_anime_mappings(AnimeMappingQuery {
            anilist_id: Some(111),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(old_lookup.is_empty(), "old Fribb mapping must be replaced");
    let new_lookup = rt
        .catalog
        .lookup_anime_mappings(AnimeMappingQuery {
            anilist_id: Some(555),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(new_lookup.len(), 1);
    assert_eq!(new_lookup[0].media_type, "MOVIE");
}

#[tokio::test]
async fn catalog_audit_rematch_collection_unlink_and_job_handlers() {
    use marquee_core::{
        EnqueueJobRequest, MetadataSettings, UpdateMetadataSettingsInput,
    };
    use marquee_domain::{JobState, QueueClass};
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::{TmdbClient, TmdbPreferences};
    use secrecy::SecretString;
    use wiremock::matchers::{method, path, path_regex};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let (_dir, rt) = test_runtime().await;
    let server = MockServer::start().await;

    // 1. Movie rematch unlinks stale collection_parts.media_item_id on the old collection.
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Franchise Part 1".to_string(),
            year: Some(2015),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "51001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let old_col = rt
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 77001,
            title: "Old Trilogy".to_string(),
            overview: None,
            poster_url: None,
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 51001,
                title: "Franchise Part 1".to_string(),
                year: Some(2015),
                poster_url: None,
                release_date: Some("2015-05-01".to_string()),
            }],
        })
        .await
        .unwrap();
    assert_eq!(old_col.summary.available_count, 1);
    assert_eq!(old_col.parts[0].media_item_id, Some(movie.id));

    Mock::given(method("GET"))
        .and(path("/movie/51002"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 51002,
            "title": "Standalone Film",
            "release_date": "2024-03-01",
            "status": "Released",
            "imdb_id": "",
            "external_ids": { "imdb_id": "" },
            "release_dates": {"results": []},
            "genres": [{"id": 1, "name": "Action"}, {"id": 2, "name": "action"}]
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let rematched = rt
        .catalog
        .refresh_metadata_with_tmdb(movie.id, &tmdb, Some(51002))
        .await
        .unwrap();
    assert_eq!(rematched.collection_id, None);
    assert_eq!(rematched.external_ids.len(), 1, "empty imdb_id must be ignored");
    assert_eq!(rematched.genres.len(), 1, "duplicate TMDB genres must be deduped");

    let old_col_after = rt.catalog.get_collection(old_col.summary.id).await.unwrap();
    assert_eq!(
        old_col_after.summary.available_count, 0,
        "rematching a movie must unlink stale collection_parts.media_item_id"
    );
    assert_eq!(old_col_after.parts[0].media_item_id, None);

    // 2. MetadataRefreshJobHandler prioritizes never-synced items (last_metadata_sync_at IS NULL)
    //    ahead of already-synced items.
    let unsynced_movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Never Synced Film".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(90),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "51003".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    assert!(unsynced_movie.last_metadata_sync_at.is_none());

    Mock::given(method("GET"))
        .and(path("/movie/51003"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 51003,
            "title": "Never Synced Film Refreshed",
            "release_date": "2025-01-10",
            "status": "Released",
            "external_ids": {},
            "release_dates": {"results": []},
            "genres": []
        })))
        .mount(&server)
        .await;

    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: server.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: Some("test-key".to_string()),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
        })
        .await
        .unwrap();

    let refresh_enq = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_METADATA_REFRESH.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: None,
            priority: 5,
            payload: serde_json::json!({ "limit": 1 }),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    let mut refresh_job = rt.jobs.get(refresh_enq.job_id).await.unwrap();
    for _ in 0..100 {
        if matches!(refresh_job.state, JobState::Succeeded | JobState::Failed) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        refresh_job = rt.jobs.get(refresh_enq.job_id).await.unwrap();
    }
    assert_eq!(refresh_job.state, JobState::Succeeded);
    let refresh_res = refresh_job.result.unwrap();
    assert_eq!(refresh_res["refreshed"], 1);
    let synced_now = rt.catalog.get_item(unsynced_movie.id).await.unwrap();
    assert_eq!(synced_now.title, "Never Synced Film Refreshed");
    assert!(
        synced_now.last_metadata_sync_at.is_some(),
        "unsynced item must be selected before already-synced items when limit=1"
    );

    // 3. CollectionSyncJobHandler syncs >200 collections (no 200-item PageRequest clamp).
    // Seed 204 additional collections (total 205 including old_col).
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                use chrono::Utc;
                use marquee_db::entities::collections;
                use sea_orm::{EntityTrait, Set};
                let now = Utc::now().fixed_offset();
                let models: Vec<collections::ActiveModel> = (1..=204)
                    .map(|i| collections::ActiveModel {
                        tmdb_id: Set(80_000 + i),
                        title: Set(format!("Seeded Collection {i:03}")),
                        overview: Set(None),
                        poster_url: Set(None),
                        backdrop_url: Set(None),
                        monitored: Set(false),
                        library_id: Set(None),
                        root_folder_id: Set(None),
                        quality_profile_id: Set(None),
                        minimum_availability: Set("released".to_string()),
                        search_on_add: Set(false),
                        last_synced_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    })
                    .collect();
                collections::Entity::insert_many(models).exec(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path_regex(r"^/collection/\d+$"))
        .respond_with(|req: &Request| {
            let cid: i32 = req
                .url
                .path()
                .rsplit('/')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(1);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": cid,
                "name": format!("Synced Collection {cid}"),
                "parts": []
            }))
        })
        .mount(&server)
        .await;

    let col_enq = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: marquee_core::JOB_COLLECTION_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: None,
            priority: 5,
            payload: serde_json::json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    let mut col_job = rt.jobs.get(col_enq.job_id).await.unwrap();
    for _ in 0..400 {
        if matches!(col_job.state, JobState::Succeeded | JobState::Failed) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        col_job = rt.jobs.get(col_enq.job_id).await.unwrap();
    }
    assert_eq!(col_job.state, JobState::Succeeded);
    let col_sync_res = col_job.result.unwrap();
    assert_eq!(
        col_sync_res["synced"], 205,
        "CollectionSyncJobHandler must sync all 205 collections without truncating at 200"
    );
    assert_eq!(col_sync_res["failed"], 0);
}

#[tokio::test]
async fn rematch_merge_if_exists_moves_targets_files_and_populates_lookup_local_ids() {
    use marquee_core::{MetadataSettings, UpdateMetadataSettingsInput};
    use marquee_db::entities::media_files;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::{TmdbClient, TmdbPreferences};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use secrecy::SecretString;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, rt) = test_runtime().await;
    let server = MockServer::start().await;

    let rf1_path = dir.path().join("movies_hd");
    let rf2_path = dir.path().join("movies_4k");
    std::fs::create_dir_all(&rf1_path).unwrap();
    std::fs::create_dir_all(&rf2_path).unwrap();

    let lib1 = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies HD".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
            root_folders: vec![rf1_path.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf1_id = lib1.root_folders[0].id;

    let lib2 = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 4K".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
            root_folders: vec![rf2_path.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let rf2_id = lib2.root_folders[0].id;

    // Existing matched movie with TMDB ID 438631
    let existing = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune".to_string(),
            year: Some(2021),
            overview: Some("Arrakis".to_string()),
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

    let existing_target = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: existing.id,
            library_id: lib1.id,
            root_folder_id: rf1_id,
            label: "Default".to_string(),
            folder_path: "Dune (2021)".to_string(),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Unmatched duplicate movie with two targets:
    // - One in lib1 with colliding label "Default" + edition "Director's Cut" and an attached media file
    // - One in lib2 with label "Default" (different library, no collision)
    let unmatched = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune Part One Alternate".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![],
            aliases: vec![UpsertAliasInput {
                alias: "Dune Custom Alias".to_string(),
                language: None,
                source: "manual".to_string(),
            }],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let dup_target_lib1 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: unmatched.id,
            library_id: lib1.id,
            root_folder_id: rf1_id,
            label: "Default".to_string(),
            folder_path: "Dune (2021) {edition-Director's Cut}".to_string(),
            quality_profile_id: None,
            monitored: false,
            monitor_preset: MonitorPreset::All,
            edition: Some("Director's Cut".to_string()),
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    let dup_target_lib2 = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: unmatched.id,
            library_id: lib2.id,
            root_folder_id: rf2_id,
            label: "Default".to_string(),
            folder_path: "Dune (2021) 4K".to_string(),
            quality_profile_id: None,
            monitored: false,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    // Attach a media_file to dup_target_lib1
    let now = chrono::Utc::now().fixed_offset();
    let dup_t1_id = dup_target_lib1.summary.id.as_i64();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                media_files::ActiveModel {
                    version_target_id: Set(dup_t1_id),
                    relative_path: Set("Dune.2021.Directors.Cut.1080p.mkv".to_string()),
                    size_bytes: Set(8_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    // 1. Lookup by alternate term cross-references TMDB hit against local media_external_ids
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "id": 438631,
                "title": "Dune",
                "original_title": "Dune",
                "release_date": "2021-09-15"
            }]
        })))
        .mount(&server)
        .await;
    rt.settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: server.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: Some("test-key".to_string()),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
        })
        .await
        .unwrap();

    let hits = rt
        .read_models
        .lookup_movies(Some("Unrelated Foreign Search Term"), None, None)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].tmdb_id, Some(438631));
    assert_eq!(
        hits[0].local_media_item_id,
        Some(existing.id),
        "TMDB search hits must populate local_media_item_id even when local title does not match term"
    );

    // 2. Without merge_if_exists, rematching to an existing TMDB ID returns Conflict naming the owner
    let conflict_err = rt
        .catalog
        .rematch_media_item_with_settings(
            unmatched.id,
            &tmdb,
            438631,
            false,
            Some(&rt.quality),
            Some(&rt.settings),
        )
        .await
        .unwrap_err();
    match conflict_err {
        CoreError::Conflict(msg) => {
            assert!(msg.contains("already uses this TMDB ID"), "got: {msg}");
            assert!(msg.contains("Dune"), "got: {msg}");
        }
        other => panic!("expected Conflict, got {other:?}"),
    }

    // 3. With merge_if_exists = true, unmatched item merges cleanly into existing item
    let merged = rt
        .catalog
        .rematch_media_item_with_settings(
            unmatched.id,
            &tmdb,
            438631,
            true,
            Some(&rt.quality),
            Some(&rt.settings),
        )
        .await
        .unwrap();
    assert_eq!(merged.id, existing.id);
    assert!(
        merged
            .aliases
            .iter()
            .any(|a| a.alias == "Dune Custom Alias" && a.source == "manual"),
        "manual alias from source item must be preserved"
    );

    // Duplicate unmatched media_item must be deleted
    assert!(matches!(
        rt.catalog.get_item(unmatched.id).await,
        Err(CoreError::NotFound(_))
    ));

    // All three version targets now live on `existing.id` with non-colliding labels
    let all_targets = rt
        .targets
        .list_targets(
            TargetListFilter {
                media_item_id: Some(existing.id),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .unwrap()
        .items;
    assert_eq!(all_targets.len(), 3);

    let t_orig = all_targets
        .iter()
        .find(|t| t.id == existing_target.summary.id)
        .unwrap();
    assert_eq!(t_orig.label, "Default");

    let t_moved1 = all_targets
        .iter()
        .find(|t| t.id == dup_target_lib1.summary.id)
        .unwrap();
    assert_eq!(t_moved1.library_id, lib1.id);
    assert_eq!(
        t_moved1.label, "Director's Cut",
        "colliding 'Default' label in same library must disambiguate using edition"
    );
    assert_eq!(t_moved1.file_count, 1);
    assert_eq!(t_moved1.total_size_bytes, 8_000_000_000);

    let t_moved2 = all_targets
        .iter()
        .find(|t| t.id == dup_target_lib2.summary.id)
        .unwrap();
    assert_eq!(t_moved2.library_id, lib2.id);
    assert_eq!(
        t_moved2.label, "Default",
        "non-colliding label in a different library must remain unchanged"
    );

    // Verify media_file stayed attached to moved target
    let moved_files = media_files::Entity::find()
        .filter(media_files::Column::VersionTargetId.eq(dup_t1_id))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(moved_files.len(), 1);
}

#[tokio::test]
async fn library_delete_cleans_orphans_and_rematch_reclaims_ghost_orphans() {
    use chrono::Duration;
    use marquee_db::entities::{media_external_ids, media_items};
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::metadata::{TmdbClient, TmdbPreferences};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use secrecy::SecretString;
    use tokio_util::sync::CancellationToken;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (dir, rt) = test_runtime().await;
    let server = MockServer::start().await;

    let rf_a = dir.path().join("lib_a");
    let rf_b = dir.path().join("lib_b");
    std::fs::create_dir_all(&rf_a).unwrap();
    std::fs::create_dir_all(&rf_b).unwrap();

    let lib_a = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Old Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
            root_folders: vec![rf_a.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let lib_b = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Keep Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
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
            root_folders: vec![rf_b.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    // Movie 1 only exists in Old Movies; Movie 2 exists in both Old Movies and Keep Movies.
    let exclusive_movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Exclusive Film".to_string(),
            year: Some(2020),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "880001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let shared_movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Shared Film".to_string(),
            year: Some(2021),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(110),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "880002".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();

    for (item_id, lib_id, rf_id, folder) in [
        (exclusive_movie.id, lib_a.id, lib_a.root_folders[0].id, "Exclusive (2020)"),
        (shared_movie.id, lib_a.id, lib_a.root_folders[0].id, "Shared (2021)"),
        (shared_movie.id, lib_b.id, lib_b.root_folders[0].id, "Shared 4K (2021)"),
    ] {
        rt.targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item_id,
                library_id: lib_id,
                root_folder_id: rf_id,
                label: "Default".to_string(),
                folder_path: folder.to_string(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: MonitorPreset::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Scan,
                tag_ids: vec![],
                inherit_library_defaults: false,
            })
            .await
            .unwrap();
    }

    // 1. Deleting Old Movies removes exclusive_movie (and its TMDB ID) but preserves shared_movie.
    rt.libraries.delete(lib_a.id).await.unwrap();

    assert!(matches!(
        rt.catalog.get_item(exclusive_movie.id).await,
        Err(CoreError::NotFound(_))
    ));
    let leftover_ext = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::ExternalId.eq("880001"))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert!(
        leftover_ext.is_empty(),
        "external IDs for orphaned movies must be removed on library delete"
    );
    assert!(rt.catalog.get_item(shared_movie.id).await.is_ok());

    // 2. Rematch automatically reclaims a pre-existing ghost orphan (zero targets) without conflict.
    let ghost = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Ghost Leftover".to_string(),
            year: Some(2019),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![
                (ExternalIdProvider::TmdbMovie, "880003".to_string()),
                (ExternalIdProvider::Imdb, "tt8800003".to_string()),
            ],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let unmatched = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Real Unmatched Film".to_string(),
            year: Some(2019),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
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
            media_item_id: unmatched.id,
            library_id: lib_b.id,
            root_folder_id: lib_b.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Real Film (2019)".to_string(),
            quality_profile_id: None,
            monitored: false,
            monitor_preset: MonitorPreset::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Scan,
            tag_ids: vec![],
            inherit_library_defaults: false,
        })
        .await
        .unwrap();

    Mock::given(method("GET"))
        .and(path("/movie/880003"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 880003,
            "title": "Real Film",
            "release_date": "2019-06-15",
            "status": "Released",
            "imdb_id": "tt8800003",
            "external_ids": { "imdb_id": "tt8800003" },
            "release_dates": {"results": []},
            "genres": []
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("test-key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let rematched = rt
        .catalog
        .rematch_media_item_with_settings(
            unmatched.id,
            &tmdb,
            880003,
            false,
            Some(&rt.quality),
            Some(&rt.settings),
        )
        .await
        .unwrap();
    assert_eq!(rematched.id, unmatched.id);
    assert_eq!(rematched.title, "Real Film");
    assert!(matches!(
        rt.catalog.get_item(ghost.id).await,
        Err(CoreError::NotFound(_))
    ));

    // 3. Housekeeping prunes aged (>1h) orphaned media_items while preserving recent orphans & active items.
    let aged_orphan = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Aged Orphan".to_string(),
            year: Some(2018),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "880004".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let fresh_orphan = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Fresh Orphan".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "880005".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let two_hours_ago = (chrono::Utc::now() - Duration::hours(2)).fixed_offset();
    let aged_id = aged_orphan.id.as_i64();
    let active_id = shared_movie.id.as_i64();
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                for id in [aged_id, active_id] {
                    let row = media_items::Entity::find_by_id(id)
                        .one(tx)
                        .await?
                        .unwrap();
                    let mut am: media_items::ActiveModel = row.into();
                    am.updated_at = Set(two_hours_ago);
                    am.update(tx).await?;
                }
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let summary = rt
        .jobs
        .prune_housekeeping(&CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(summary.orphaned_media_items_pruned, 1);
    assert!(matches!(
        rt.catalog.get_item(aged_orphan.id).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(rt.catalog.get_item(fresh_orphan.id).await.is_ok());
    assert!(rt.catalog.get_item(shared_movie.id).await.is_ok());
}




