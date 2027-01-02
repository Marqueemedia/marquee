//! Dashboard, browse, virtual libraries, wanted, calendar, discover lookup, and default-library lifecycle tests.

use super::*;

#[tokio::test]
async fn read_models_dashboard_browse_virtual_libraries_wanted_and_calendar() {
    let (runtime, dir) = boot_runtime().await;

    let root_dir = dir.path().join("movies");
    let tv_root_dir = dir.path().join("tv");
    std::fs::create_dir_all(&root_dir).unwrap();
    std::fs::create_dir_all(&tv_root_dir).unwrap();

    let profile = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Test HD-1080p".to_string(),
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
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "HDTV-720p".to_string(),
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
        .expect("create quality profile");

    let lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Main Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(profile.id),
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
            root_folders: vec![root_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create library");
    let rf_id = lib.root_folders[0].id;

    // Movie A: missing monitored
    let movie_a = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: Some("PG-13".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: Some(
                (Utc::now().date_naive() + Duration::days(2))
                    .format("%Y-%m-%d")
                    .to_string(),
            ),
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "329865".to_string())],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie A");

    let target_a = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_a.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Arrival (2016)".to_string(),
            quality_profile_id: Some(profile.id),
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
        .expect("create target A");

    // Movie B: has 720p file (cutoff unmet vs Bluray-1080p)
    let movie_b = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Blade Runner 2049".to_string(),
            year: Some(2017),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(164),
            content_rating: Some("R".to_string()),
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "335984".to_string())],
            aliases: vec![],
            genres: vec!["Sci-Fi".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert movie B");

    let target_b = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie_b.id,
            library_id: lib.id,
            root_folder_id: rf_id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
            quality_profile_id: Some(profile.id),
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
        .expect("create target B");

    let src_file = dir.path().join("Blade.Runner.2049.2017.720p.HDTV.x264.mkv");
    std::fs::write(&src_file, vec![0u8; 4096]).unwrap();
    runtime
        .importer
        .import_file(ImportFileRequest {
            source_path: src_file,
            version_target_id: target_b.summary.id,
            episode_ids: vec![],
            mode: ImportMode::Copy,
            replace_existing: true,
            tracked_download_id: None,
            source_title: Some("Blade.Runner.2049.2017.720p.HDTV.x264".to_string()),
            protocol: None,
            indexer_name: None,
            download_client_name: None,
        })
        .await
        .expect("import movie B");

    // Series C: 1 past aired missing episode + 1 upcoming episode in 3 days
    let series_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: Some(profile.id),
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
            root_folders: vec![tv_root_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create series lib");

    let series_c = runtime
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
            content_rating: Some("TV-MA".to_string()),
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: Some("Apple TV+".to_string()),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::TmdbTv, "95396".to_string())],
            aliases: vec![],
            genres: vec!["Thriller".to_string()],
            synced_now: true,
        })
        .await
        .expect("upsert series C");

    let yesterday = (Utc::now().date_naive() - Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let in_three_days = (Utc::now().date_naive() + Duration::days(3))
        .format("%Y-%m-%d")
        .to_string();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_c.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some(yesterday.clone()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Good News About Hell".to_string()),
                        overview: None,
                        air_date: Some(yesterday),
                        air_timestamp: None,
                        runtime_mins: Some(55),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Half Loop".to_string()),
                        overview: None,
                        air_date: Some(in_three_days),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                ],
            }],
            Some(&runtime.quality),
        )
        .await
        .expect("sync episodes");

    let _target_c = runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: series_c.id,
            library_id: series_lib.id,
            root_folder_id: series_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance".to_string(),
            quality_profile_id: Some(profile.id),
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
        .expect("create target C");

    // 1. Dashboard summary
    let dash = runtime.read_models.dashboard().await.expect("dashboard");
    assert_eq!(dash.total_movies, 2);
    assert_eq!(dash.total_series, 1);
    assert_eq!(dash.missing_monitored_movies, 1);
    assert_eq!(dash.missing_monitored_episodes, 1); // Only aired S01E01; S01E02 (+3d) is unaired
    assert_eq!(dash.cutoff_unmet_targets, 1);
    assert!(dash.upcoming.len() >= 2); // Arrival digital release + Severance S01E02

    // 2. Browse with facets + scrubber
    let browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::SortTitle,
            sort_dir: SortDirection::Asc,
            include_facets: true,
            include_scrubber: true,
            ..Default::default()
        })
        .await
        .expect("browse");
    assert_eq!(browse.total, 3);
    assert_eq!(browse.items[0].version_target_id, target_a.summary.id);
    assert!(browse.facets.is_some());
    assert_eq!(browse.scrubber.as_ref().unwrap().len(), 3); // A, B, S
    assert!(browse.total_size_bytes > 0);
    assert_eq!(browse.missing_count, 2); // Arrival (missing movie) + Severance (missing aired S01E01)

    // 2b. Server aggregates stay full-query even when paginated (page_size = 1)
    let paged_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::Added,
            sort_dir: SortDirection::Desc,
            page: Some(1),
            page_size: Some(1),
            ..Default::default()
        })
        .await
        .expect("paged browse");
    assert_eq!(paged_browse.items.len(), 1);
    assert_eq!(paged_browse.total, 3);
    assert_eq!(paged_browse.total_size_bytes, browse.total_size_bytes);
    assert_eq!(paged_browse.missing_count, 2);

    // 2c. starts_with must be honored on non-SortTitle sorts (SQL fast-path guard)
    let starts_s = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            sort_by: BrowseSortField::Added,
            sort_dir: SortDirection::Desc,
            starts_with: Some("S".to_string()),
            ..Default::default()
        })
        .await
        .expect("browse starts_with S");
    assert_eq!(starts_s.total, 1);
    assert_eq!(starts_s.items[0].title, "Severance");

    // 2d. wanted_missing & wanted_cutoff filters
    let browse_missing = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            wanted_missing: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse wanted_missing");
    assert_eq!(browse_missing.total, 2);

    let browse_cutoff = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            wanted_cutoff: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse wanted_cutoff");
    assert_eq!(browse_cutoff.total, 1);

    // 2e. Disjunctive facets keep sibling media_types visible when filtering by one media_type
    let movie_filtered = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            media_type: Some(MediaType::Movie),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse movie disjunctive facets");
    assert_eq!(movie_filtered.total, 2);
    let mt_facets = &movie_filtered.facets.as_ref().unwrap().media_types;
    assert!(mt_facets.iter().any(|b| b.value == "movie" && b.count == 2));
    assert!(mt_facets.iter().any(|b| b.value == "series" && b.count == 1));

    // 2b. Content ratings on browse cards, disjunctive facets, query filter, and catalog filter
    assert_eq!(browse.items[0].content_rating.as_deref(), Some("PG-13"));
    assert_eq!(browse.items[1].content_rating.as_deref(), Some("R"));
    assert_eq!(browse.items[2].content_rating.as_deref(), Some("TV-MA"));
    let cr_facets = &browse.facets.as_ref().unwrap().content_ratings;
    assert!(cr_facets.iter().any(|b| b.value == "PG-13" && b.count == 1));
    assert!(cr_facets.iter().any(|b| b.value == "R" && b.count == 1));
    assert!(cr_facets.iter().any(|b| b.value == "TV-MA" && b.count == 1));

    let pg13_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            content_rating: Some("pg-13".to_string()),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse filtered by content_rating");
    assert_eq!(pg13_browse.total, 1);
    assert_eq!(pg13_browse.items[0].title, "Arrival");
    // Disjunctive facets still show all ratings in scope.
    assert_eq!(
        pg13_browse
            .facets
            .as_ref()
            .unwrap()
            .content_ratings
            .len(),
        3
    );

    let r_catalog = runtime
        .catalog
        .list_items(
            MediaCatalogFilter {
                content_rating: Some("r".to_string()),
                ..Default::default()
            },
            PageRequest::default(),
        )
        .await
        .expect("catalog list filtered by content_rating");
    assert_eq!(r_catalog.total, 1);
    assert_eq!(r_catalog.items[0].title, "Blade Runner 2049");

    // 3. Virtual library CRUD & evaluation
    let vl = runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Missing Movies".to_string(),
            media_type: VirtualMediaType::Movie,
            rules: VirtualLibraryRules {
                has_file: Some(false),
                ..Default::default()
            },
            enabled: true,
        })
        .await
        .expect("create virtual library");

    let vl_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            virtual_library_id: Some(vl.id),
            ..Default::default()
        })
        .await
        .expect("browse virtual library");
    assert_eq!(vl_browse.total, 1);
    assert_eq!(vl_browse.items[0].title, "Arrival");

    let vl_rated = runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "PG-13 & TV-MA".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules {
                content_ratings: vec!["PG-13".to_string(), "TV-MA".to_string()],
                ..Default::default()
            },
            enabled: true,
        })
        .await
        .expect("create content-rated virtual library");
    let vl_rated_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            virtual_library_id: Some(vl_rated.id),
            sort_by: BrowseSortField::SortTitle,
            sort_dir: SortDirection::Asc,
            ..Default::default()
        })
        .await
        .expect("browse content-rated virtual library");
    assert_eq!(vl_rated_browse.total, 2);
    assert_eq!(vl_rated_browse.items[0].title, "Arrival");
    assert_eq!(vl_rated_browse.items[1].title, "Severance");

    // 3b. Lightweight unmatched count matches full list_unmatched (global & per-library)
    let unmatched_full = runtime.catalog.list_unmatched(None).await.expect("list unmatched");
    let unmatched_cnt = runtime.catalog.count_unmatched(None).await.expect("count unmatched");
    assert_eq!(unmatched_cnt.unmatched_items_count, unmatched_full.unmatched_items.len());
    assert_eq!(unmatched_cnt.unmatched_files_count, unmatched_full.unmatched_files.len());
    assert_eq!(unmatched_cnt.total_count, unmatched_full.total_count);

    let series_unmatched_full = runtime
        .catalog
        .list_unmatched(Some(series_lib.id))
        .await
        .expect("list series unmatched");
    let series_unmatched_cnt = runtime
        .catalog
        .count_unmatched(Some(series_lib.id))
        .await
        .expect("count series unmatched");
    assert_eq!(
        series_unmatched_cnt.total_count,
        series_unmatched_full.total_count
    );

    // 4. Wanted missing & cutoff
    let missing = runtime
        .read_models
        .wanted_missing(WantedFilter::default())
        .await
        .expect("wanted missing");
    // Only Severance S01E01 (aired yesterday); Arrival (digital release +2d) and S01E02 (+3d) are unreleased.
    assert_eq!(missing.total, 1);
    let missing_all = runtime
        .read_models
        .wanted_missing(WantedFilter {
            include_unreleased: true,
            ..Default::default()
        })
        .await
        .expect("wanted missing including unreleased");
    assert_eq!(missing_all.total, 3);

    let cutoff = runtime
        .read_models
        .wanted_cutoff(WantedFilter::default())
        .await
        .expect("wanted cutoff");
    assert_eq!(cutoff.total, 1);
    assert_eq!(cutoff.items[0].title, "Blade Runner 2049");

    // 5. Calendar & .ics feed
    let start = Utc::now().date_naive() - Duration::days(2);
    let end = Utc::now().date_naive() + Duration::days(5);
    let ics = runtime
        .read_models
        .calendar_ics(start, end, false)
        .await
        .expect("calendar ics");
    assert!(ics.contains("BEGIN:VCALENDAR"));
    assert!(ics.contains("Severance S01E02"));
    assert!(ics.contains("Arrival"));
    assert!(ics.contains("END:VCALENDAR"));
}
#[tokio::test]
async fn read_models_audit_vl_validation_calendar_wanted_and_local_alias_lookup() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Virtual library validation: reject control chars & inverted year_min/year_max; allow CJK.
    let bad_ctrl = runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Bad\nVL".to_string(),
            media_type: VirtualMediaType::Any,
            rules: VirtualLibraryRules::default(),
            enabled: true,
        })
        .await;
    assert!(matches!(
        bad_ctrl,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let bad_years = runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "Inverted Years".to_string(),
            media_type: VirtualMediaType::Movie,
            rules: VirtualLibraryRules {
                year_min: Some(2025),
                year_max: Some(2020),
                ..Default::default()
            },
            enabled: true,
        })
        .await;
    assert!(matches!(
        bad_years,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let cjk_vl = runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: "進".repeat(100),
            media_type: VirtualMediaType::Anime,
            rules: VirtualLibraryRules::default(),
            enabled: true,
        })
        .await
        .expect("100-char CJK virtual library name must succeed");
    assert_eq!(cjk_vl.name.chars().count(), 100);

    // 2. Local SQL lookup matches via media_aliases and handles LIKE wildcards + NUL bytes safely.
    let movie = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: Some(2001),
            overview: Some("Chihiro enters a spirit world.".to_string()),
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(125),
            content_rating: None,
            original_language: Some("ja".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
            aliases: vec![marquee_core::UpsertAliasInput {
                alias: "Sen to Chihiro no Kamikakushi".to_string(),
                language: Some("ja".to_string()),
                source: "manual".to_string(),
            }],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let by_alias = runtime
        .read_models
        .lookup_movies(Some("Kamikakushi"), None, None)
        .await
        .unwrap();
    assert_eq!(by_alias.len(), 1);
    assert_eq!(by_alias[0].local_media_item_id, Some(movie.id));

    // Wildcard "%" must not match Spirited Away; NUL byte must not crash SQL.
    let wildcard = runtime
        .read_models
        .lookup_movies(Some("%\0"), None, None)
        .await
        .unwrap();
    assert!(wildcard.is_empty());

    // 3. Calendar returns empty when start > end, and browse/wanted handle extreme page numbers.
    let today = Utc::now().date_naive();
    let inverted_cal = runtime
        .read_models
        .calendar(today + Duration::days(5), today, true)
        .await
        .unwrap();
    assert!(inverted_cal.is_empty());

    let extreme_browse = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            page: Some(u64::MAX),
            search: Some("test\0nul".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(extreme_browse.page, 10_000);
    assert!(extreme_browse.items.is_empty());

    let extreme_wanted = runtime
        .read_models
        .wanted_missing(WantedFilter {
            page: Some(u64::MAX),
            page_size: Some(200),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(extreme_wanted.page, 10_000);
    assert!(extreme_wanted.items.is_empty());
}
#[tokio::test]
async fn read_models_audit_discover_and_lookup_respect_custom_tmdb_base_url_and_movie_imdb() {
    use marquee_core::MetadataSettings;
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: mock.uri(),
                ..MetadataSettings::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("test-tmdb-key".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    // Seed a local movie so discover cross-reference marks it `in_library: true`.
    let local_matrix = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "The Matrix".to_string(),
            year: Some(1999),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(136),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "603".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    // 1. discover_shelf respects custom tmdb_base_url and cross-references local library.
    Mock::given(method("GET"))
        .and(path("/trending/all/week"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "results": [
                {
                    "id": 603,
                    "media_type": "movie",
                    "title": "The Matrix",
                    "release_date": "1999-03-30",
                    "overview": "Red pill or blue pill."
                },
                {
                    "id": 604,
                    "media_type": "movie",
                    "title": "The Matrix Reloaded",
                    "release_date": "2003-05-15",
                    "overview": "Sequel."
                }
            ]
        })))
        .mount(&mock)
        .await;

    let shelf = runtime
        .read_models
        .discover_shelf("trending", 1)
        .await
        .expect("discover_shelf must use custom tmdb_base_url");
    assert_eq!(shelf.len(), 2);
    assert!(shelf[0].in_library);
    assert_eq!(shelf[0].media_item_id, Some(local_matrix.id));
    assert!(!shelf[1].in_library);

    // Invalid shelf name rejected before hitting TMDB.
    let bad_shelf = runtime.read_models.discover_shelf("bad\nshelf", 1).await;
    assert!(matches!(
        bad_shelf,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. lookup_movies resolves IMDb ID via TMDB /find/{imdb_id} when not in local catalog.
    Mock::given(method("GET"))
        .and(path("/find/tt0137523"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "movie_results": [{
                "id": 550,
                "title": "Fight Club",
                "release_date": "1999-10-15",
                "overview": "First rule."
            }],
            "tv_results": []
        })))
        .mount(&mock)
        .await;

    let found_by_imdb = runtime
        .read_models
        .lookup_movies(None, None, Some("tt0137523"))
        .await
        .unwrap();
    assert_eq!(found_by_imdb.len(), 1);
    assert_eq!(found_by_imdb[0].title, "Fight Club");
    assert_eq!(found_by_imdb[0].tmdb_id, Some(550));
    assert_eq!(found_by_imdb[0].imdb_id.as_deref(), Some("tt0137523"));
    assert_eq!(found_by_imdb[0].local_media_item_id, None);
}
#[tokio::test]
async fn browse_has_versions_filter() {
    let (runtime, dir) = boot_runtime().await;
    let root_hd = dir.path().join("movies-hd");
    let root_4k = dir.path().join("movies-4k");
    std::fs::create_dir_all(&root_hd).unwrap();
    std::fs::create_dir_all(&root_4k).unwrap();

    let lib_hd = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies HD".to_string(),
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
            root_folders: vec![root_hd.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create HD library");

    let lib_4k = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies 4K".to_string(),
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
            root_folders: vec![root_4k.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create 4K library");

    // 1. Movie with 2 versions in the same library
    let dune = runtime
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
        .expect("upsert Dune");

    for (label, folder) in [("1080p", "Dune (2021) - 1080p"), ("4K", "Dune (2021) - 4K")] {
        runtime
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: dune.id,
                library_id: lib_hd.id,
                root_folder_id: lib_hd.root_folders[0].id,
                label: label.to_string(),
                folder_path: folder.to_string(),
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
            .expect("create Dune version");
    }

    // 2. Movie with 2 versions across 2 different libraries
    let arrival = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Arrival".to_string(),
            year: Some(2016),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(116),
            content_rating: Some("PG-13".to_string()),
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
        .expect("upsert Arrival");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: arrival.id,
            library_id: lib_hd.id,
            root_folder_id: lib_hd.root_folders[0].id,
            label: "Movies HD".to_string(),
            folder_path: "Arrival (2016)".to_string(),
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
        .expect("create Arrival HD");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: arrival.id,
            library_id: lib_4k.id,
            root_folder_id: lib_4k.root_folders[0].id,
            label: "Movies 4K".to_string(),
            folder_path: "Arrival (2016)".to_string(),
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
        .expect("create Arrival 4K");

    // 3. Single-version movie
    let ex_machina = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Ex Machina".to_string(),
            year: Some(2014),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(108),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "264660".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert Ex Machina");

    runtime
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: ex_machina.id,
            library_id: lib_hd.id,
            root_folder_id: lib_hd.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Ex Machina (2014)".to_string(),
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
        .expect("create Ex Machina");

    // Unfiltered returns all 5 version targets
    let all = runtime
        .read_models
        .browse(LibraryBrowseQuery::default())
        .await
        .expect("browse all");
    assert_eq!(all.total, 5);

    // has_versions = true returns only targets belonging to multi-version titles (Dune x2 + Arrival x2)
    let multi = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            has_versions: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse has_versions=true");
    assert_eq!(multi.total, 4);
    assert!(multi.items.iter().all(|c| c.title != "Ex Machina"));

    // has_versions = false returns only single-version titles (Ex Machina)
    let single = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            has_versions: Some(false),
            ..Default::default()
        })
        .await
        .expect("browse has_versions=false");
    assert_eq!(single.total, 1);
    assert_eq!(single.items[0].title, "Ex Machina");

    // Scoped to HD library with has_versions = true still includes Arrival (its sibling lives in 4K)
    let hd_multi = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            has_versions: Some(true),
            ..Default::default()
        })
        .await
        .expect("browse HD has_versions=true");
    assert_eq!(hd_multi.total, 3);
    assert!(hd_multi.items.iter().any(|c| c.title == "Arrival"));
    assert!(hd_multi.items.iter().all(|c| c.title != "Ex Machina"));

    // Label filter (case-insensitive) + disjunctive labels facet
    let label_4k = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            label: Some("4k".to_string()),
            include_facets: true,
            ..Default::default()
        })
        .await
        .expect("browse label=4k");
    assert_eq!(label_4k.total, 1);
    assert_eq!(label_4k.items[0].title, "Dune");
    assert_eq!(label_4k.items[0].label, "4K");
    let label_facets = &label_4k.facets.as_ref().unwrap().labels;
    assert!(label_facets.iter().any(|b| b.value == "4K" && b.count == 1));
    assert!(label_facets.iter().any(|b| b.value == "1080p" && b.count == 1));
    assert!(label_facets.iter().any(|b| b.value == "Default" && b.count == 1));

    // Bulk edit version label: succeeds for distinct titles, rejects duplicate (library, media_item, label)
    let ex_id = single.items[0].version_target_id;
    let arrival_hd_id = hd_multi
        .items
        .iter()
        .find(|c| c.title == "Arrival")
        .unwrap()
        .version_target_id;
    let dune_ids: Vec<_> = hd_multi
        .items
        .iter()
        .filter(|c| c.title == "Dune")
        .map(|c| c.version_target_id)
        .collect();
    assert_eq!(dune_ids.len(), 2);

    // Updating Ex Machina + Arrival HD to "1080p" succeeds
    let updated = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: vec![ex_id, arrival_hd_id],
            label: Some("1080p".to_string()),
            ..Default::default()
        })
        .await
        .expect("bulk update version label");
    assert_eq!(updated.len(), 2);
    assert!(updated.iter().all(|t| t.label == "1080p"));

    // Updating both Dune versions in the same library to the same label returns Conflict
    let intra_err = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: dune_ids.clone(),
            label: Some("IMAX".to_string()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(intra_err, marquee_core::CoreError::Conflict(_)));

    // Updating one Dune version ("1080p") to match its sibling's label ("4K") returns Conflict
    let dune_1080_id = all
        .items
        .iter()
        .find(|c| c.title == "Dune" && c.label == "1080p")
        .unwrap()
        .version_target_id;
    let sibling_err = runtime
        .targets
        .bulk_update_targets(marquee_core::BulkUpdateTargetsInput {
            target_ids: vec![dune_1080_id],
            label: Some("4K".to_string()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(sibling_err, marquee_core::CoreError::Conflict(_)));

    // Rating sync + sort_by = Rating (COALESCE(imdb_rating, tmdb_rating) with NULLS LAST)
    let mut imdb_map = std::collections::HashMap::new();
    imdb_map.insert("tt1160419".to_string(), (8.0_f64, 850_000_i32));
    imdb_map.insert("tt2543164".to_string(), (7.9_f64, 780_000_i32));
    // Link IMDb IDs to Dune and Arrival (leave Ex Machina unrated)
    use sea_orm::Set;
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                use sea_orm::ActiveModelTrait;
                for (mid, imdb_id) in [(dune.id.as_i64(), "tt1160419"), (arrival.id.as_i64(), "tt2543164")] {
                    marquee_db::entities::media_external_ids::ActiveModel {
                        media_item_id: Set(mid),
                        provider: Set("imdb".to_string()),
                        external_id: Set(imdb_id.to_string()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .expect("insert imdb external ids");

    let (imdb_targets, has_unrated) = runtime
        .catalog
        .list_imdb_rating_targets()
        .await
        .expect("list imdb targets");
    assert!(has_unrated);
    assert!(imdb_targets.contains("tt1160419"));
    assert!(imdb_targets.contains("tt2543164"));

    let updated_ratings = runtime
        .catalog
        .apply_imdb_ratings(&imdb_map)
        .await
        .expect("apply imdb ratings");
    assert_eq!(updated_ratings, 2);

    let (_, has_unrated_after) = runtime
        .catalog
        .list_imdb_rating_targets()
        .await
        .expect("list imdb targets after");
    assert!(!has_unrated_after);

    let rated_desc = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            sort_by: BrowseSortField::Rating,
            sort_dir: SortDirection::Desc,
            ..Default::default()
        })
        .await
        .expect("browse rating desc");
    // Dune (8.0) x2, Arrival (7.9), Ex Machina (None, NULLS LAST)
    assert_eq!(rated_desc.items[0].title, "Dune");
    assert_eq!(rated_desc.items[0].imdb_rating, Some(8.0));
    assert_eq!(rated_desc.items[2].title, "Arrival");
    assert_eq!(rated_desc.items[2].imdb_rating, Some(7.9));
    assert_eq!(rated_desc.items.last().unwrap().title, "Ex Machina");
    assert_eq!(rated_desc.items.last().unwrap().imdb_rating, None);

    let rated_asc = runtime
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(lib_hd.id),
            sort_by: BrowseSortField::Rating,
            sort_dir: SortDirection::Asc,
            ..Default::default()
        })
        .await
        .expect("browse rating asc");
    // Arrival (7.9) first, then Dune (8.0), Ex Machina still NULLS LAST
    assert_eq!(rated_asc.items[0].title, "Arrival");
    assert_eq!(rated_asc.items.last().unwrap().title, "Ex Machina");
}
#[tokio::test]
async fn default_library_per_media_type_lifecycle() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. First movie library auto-becomes default even when is_default = false
    let movies = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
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
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create Movies");
    assert!(movies.is_default);

    // 2. Second movie library (alphabetically earlier) does NOT hijack default
    let movies_4k = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "4K Movies".to_string(),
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
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create 4K Movies");
    assert!(!movies_4k.is_default);

    // 3. Series library has its own independent default
    let series = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "TV Series".to_string(),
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
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await
        .expect("create TV Series");
    assert!(series.is_default);
    assert!(runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 4. Promoting 4K Movies atomically demotes Movies
    let promoted = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                is_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("promote 4K Movies");
    assert!(promoted.is_default);
    assert!(!runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 5. Disabling the default library promotes the remaining enabled movie library
    let disabled = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable 4K Movies");
    assert!(!disabled.is_default);
    assert!(runtime.libraries.get(movies.id).await.unwrap().is_default);

    // 6. Setting is_default = true on a disabled library is rejected
    let err = runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                is_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, marquee_core::CoreError::Validation { .. }));

    // 7. Re-enable 4K Movies, then delete Movies -> 4K Movies auto-promoted
    runtime
        .libraries
        .update(
            movies_4k.id,
            marquee_core::UpdateLibraryInput {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("re-enable 4K Movies");
    assert!(!runtime.libraries.get(movies_4k.id).await.unwrap().is_default);

    runtime.libraries.delete(movies.id).await.expect("delete Movies");
    assert!(runtime.libraries.get(movies_4k.id).await.unwrap().is_default);
}

#[tokio::test]
async fn audit_regression_root_folders_hooks_routing_wanted_and_discover() {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use marquee_core::events::DomainEvent;
    use marquee_core::hooks::TargetLifecycleHook;
    use marquee_core::{
        CoreError, CreateRoutingRuleInput, LibraryService, UpdateRoutingRuleInput, WantedFilter,
    };
    use marquee_domain::{
        ImportConflictPolicy, MediaItemId, RoutingConditions, VersionTargetId,
    };
    use sea_orm::DatabaseTransaction;

    let (runtime, dir) = boot_runtime().await;
    let base = dir.path().join("lib_root");
    let nested = base.join("sub");
    std::fs::create_dir_all(&nested).unwrap();

    // 1. Root folder normalization & overlap / traversal rejection
    let traversal_path = format!("{}/../lib_root", nested.display());
    let movie_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies Norm".to_string(),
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
            is_default: true,
            root_folders: vec![base.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create movie lib");

    let overlap_child = runtime
        .libraries
        .add_root_folder(movie_lib.id, &nested.to_string_lossy(), false)
        .await;
    assert!(
        matches!(overlap_child, Err(CoreError::Validation { .. } | CoreError::Conflict(_))),
        "nested child root folder must be rejected: {overlap_child:?}"
    );

    let traversal_res = runtime
        .libraries
        .add_root_folder(movie_lib.id, &traversal_path, false)
        .await;
    assert!(
        traversal_res.is_err(),
        "overlapping lexical '..' root folder must be rejected: {traversal_res:?}"
    );

    // 2. Cross-media_type quality profile rejection on library & routing creation, and empty-rule re-enable rejection
    let series_profile = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Series Only".to_string(),
            media_type: VirtualMediaType::Series,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "WEBDL-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                preferred_mb_per_min: None,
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
        .expect("create series profile");

    let bad_lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Bad Profile Movie Lib".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(series_profile.id),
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
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await;
    assert!(
        matches!(bad_lib, Err(CoreError::Validation { .. })),
        "cross-media_type profile on movie library must fail validation: {bad_lib:?}"
    );

    let bad_rule = runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Bad Profile Rule".to_string(),
            priority: None,
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: movie_lib.id,
            target_root_folder_id: movie_lib.root_folders[0].id,
            default_label: None,
            conditions: RoutingConditions {
                quality_profile_ids: vec![series_profile.id],
                ..Default::default()
            },
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await;
    assert!(
        matches!(bad_rule, Err(CoreError::Validation { .. })),
        "cross-media_type profile on movie routing rule must fail validation: {bad_rule:?}"
    );

    let disabled_empty_rule = runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Disabled Empty".to_string(),
            priority: None,
            enabled: false,
            media_type: MediaType::Movie,
            target_library_id: movie_lib.id,
            target_root_folder_id: movie_lib.root_folders[0].id,
            default_label: None,
            conditions: RoutingConditions::default(),
            relocate_on_import: false,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await;
    let reenable_err = match disabled_empty_rule {
        Ok(rule) => {
            runtime
                .routing
                .update_rule(
                    rule.id,
                    UpdateRoutingRuleInput {
                        enabled: Some(true),
                        name: None,
                        priority: None,
                        media_type: None,
                        target_library_id: None,
                        target_root_folder_id: None,
                        default_label: None,
                        conditions: None,
                        relocate_on_import: None,
                        auto_move_on_retag: None,
                        import_conflict_policy: None,
                        apply_to_unified_arr: None,
                    },
                )
                .await
                .unwrap_err()
        }
        Err(e) => e,
    };
    assert!(
        matches!(reenable_err, CoreError::Validation { .. }),
        "enabling a routing rule with empty conditions must fail validation: {reenable_err:?}"
    );

    // 3. Unscoped discover_shelf rejects user-scoped / import-list shelves
    let err_list = runtime.read_models.discover_shelf("list:1", 1).await;
    assert!(
        matches!(err_list, Err(CoreError::Forbidden(_))),
        "unscoped discover_shelf('list:1') must return Forbidden: {err_list:?}"
    );
    let err_wl = runtime.read_models.discover_shelf("watchlist", 1).await;
    assert!(
        matches!(err_wl, Err(CoreError::Forbidden(_))),
        "unscoped discover_shelf('watchlist') must return Forbidden: {err_wl:?}"
    );

    // 4. wanted_missing & wanted_cutoff SQL pagination across multiple targets
    let movie_profile = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            language: "any".to_string(),
            name: "Movie 4K".to_string(),
            media_type: VirtualMediaType::Movie,
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-2160p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: vec![
                QualityTierConfig {
                    preferred_mb_per_min: None,
                    name: "Bluray-2160p".to_string(),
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
        .expect("create movie profile");

    let mut created_items = Vec::new();
    let mut created_targets = Vec::new();
    for idx in 1..=3 {
        let item = runtime
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: format!("Missing Movie {idx}"),
                year: Some(2020 + idx),
                overview: None,
                status: Some("Released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(100),
                content_rating: Some("PG-13".to_string()),
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: Some("2020-01-01".to_string()),
                digital_release_date: Some("2020-03-01".to_string()),
                physical_release_date: Some("2020-04-01".to_string()),
                external_ids: vec![(ExternalIdProvider::TmdbMovie, format!("{}", 9000 + idx))],
                aliases: vec![],
                genres: vec![],
                synced_now: true,
            })
            .await
            .expect("upsert missing movie");
        let target = runtime
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: movie_lib.id,
                root_folder_id: movie_lib.root_folders[0].id,
                label: "Default".to_string(),
                folder_path: format!("Missing Movie {idx}"),
                quality_profile_id: Some(movie_profile.id),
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
            .expect("create target");
        created_items.push(item.id);
        created_targets.push(target.summary.id);
    }

    let page1 = runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: Some(movie_lib.id),
            media_type: Some(MediaType::Movie),
            media_types: None,
            include_unreleased: false,
            page: Some(1),
            page_size: Some(2),
        })
        .await
        .expect("wanted_missing page 1");
    assert_eq!(page1.total, 3);
    assert_eq!(page1.items.len(), 2);
    assert!(page1.has_more);

    let page2 = runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: Some(movie_lib.id),
            media_type: Some(MediaType::Movie),
            media_types: None,
            include_unreleased: false,
            page: Some(2),
            page_size: Some(2),
        })
        .await
        .expect("wanted_missing page 2");
    assert_eq!(page2.total, 3);
    assert_eq!(page2.items.len(), 1);
    assert!(!page2.has_more);

    let cutoff_empty = runtime
        .read_models
        .wanted_cutoff(WantedFilter {
            library_id: Some(movie_lib.id),
            media_type: Some(MediaType::Movie),
            media_types: None,
            include_unreleased: false,
            page: Some(1),
            page_size: Some(2),
        })
        .await
        .expect("wanted_cutoff empty");
    assert_eq!(cutoff_empty.total, 0);
    assert!(cutoff_empty.items.is_empty());

    // 5. LibraryService::delete fires TargetLifecycleHook for targets and orphaned media items
    #[derive(Default)]
    struct SpyTargetHook {
        deleted_targets: Mutex<Vec<VersionTargetId>>,
        deleted_media: Mutex<Vec<MediaItemId>>,
    }

    #[async_trait]
    impl TargetLifecycleHook for SpyTargetHook {
        async fn before_target_deleted_tx(
            &self,
            _tx: &DatabaseTransaction,
            version_target_id: VersionTargetId,
        ) -> Result<Vec<DomainEvent>, CoreError> {
            self.deleted_targets.lock().unwrap().push(version_target_id);
            Ok(Vec::new())
        }

        async fn before_media_deleted_tx(
            &self,
            _tx: &DatabaseTransaction,
            media_item_id: MediaItemId,
        ) -> Result<Vec<DomainEvent>, CoreError> {
            self.deleted_media.lock().unwrap().push(media_item_id);
            Ok(Vec::new())
        }
    }

    let spy = Arc::new(SpyTargetHook::default());
    let hooked_libs = LibraryService::new(runtime.db.clone())
        .with_config_store(runtime.config_store.clone())
        .with_target_hook(spy.clone());
    hooked_libs
        .delete(movie_lib.id)
        .await
        .expect("delete movie_lib with spy hook");

    let mut got_targets = spy.deleted_targets.lock().unwrap().clone();
    got_targets.sort_by_key(|id| id.as_i64());
    let mut expected_targets = created_targets;
    expected_targets.sort_by_key(|id| id.as_i64());
    assert_eq!(got_targets, expected_targets);

    let mut got_media = spy.deleted_media.lock().unwrap().clone();
    got_media.sort_by_key(|id| id.as_i64());
    let mut expected_media = created_items;
    expected_media.sort_by_key(|id| id.as_i64());
    assert_eq!(got_media, expected_media);
}
