//! Catalog upserts, collections, Fribb/episode sync, metadata refresh, edits, and audit hardening tests.

use super::*;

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
                    tvdb_id: None,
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
                    tvdb_id: None,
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
async fn catalog_like_escaping_collection_validation_and_target_path_confinement() {
    let (_dir, rt) = test_runtime().await;
    let switched = rt
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Cutoff Profile".to_string(),
            media_type: VirtualMediaType::Any,
            mode: ProfileMode::Advanced,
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
            indexer_flags: vec![],
            revision: None,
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
            indexer_flags: vec![],
            revision: None,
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
                    tvdb_id: None,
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
            default_daily_quality_profile_id: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
            indexer_flags: vec![],
            revision: None,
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
            default_daily_quality_profile_id: None,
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
            indexer_flags: vec![],
            revision: None,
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
                        tvdb_id: None,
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
                        tvdb_id: None,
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
            indexer_flags: vec![],
            revision: None,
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
            indexer_flags: vec![],
            revision: None,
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
