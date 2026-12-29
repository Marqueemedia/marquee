//! Rematch, merge-if-exists, collection unlink, job handlers, and library orphan cleanup tests.

use super::*;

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
                            tvdb_id: None,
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
                            tvdb_id: None,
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
                        tvdb_id: None,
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
            tmdb_api_key: Some(secrecy::SecretString::from("test-key".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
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
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: Some("Director's Cut".to_string()),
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
            tmdb_api_key: Some(secrecy::SecretString::from("test-key".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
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

#[tokio::test]
async fn sidecar_merge_and_rematch_hooks_sync_requests_and_import_list_provenance() {
    use marquee_core::TargetLifecycleHook;
    use marquee_core::import_lists::ImportListTargetLifecycleHook;
    use marquee_core::requests::RequestTargetLifecycleHook;
    use marquee_db::entities::{
        import_list_managed_targets, import_lists, media_requests, users,
    };
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let (dir, rt) = test_runtime().await;
    let rf_dir = dir.path().join("movies-hooks");
    std::fs::create_dir_all(&rf_dir).unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Hook Movies".to_string(),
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
            root_folders: vec![rf_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();

    let src = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Wrong Match".to_string(),
            year: Some(2001),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "91001".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let dst = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: "Canonical Movie".to_string(),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: Some("https://img.example/poster.jpg".to_string()),
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "92002".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: dst.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "1080p".to_string(),
            folder_path: "Canonical Movie (2024)".to_string(),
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

    let (req_id, list_id) = rt
        .db
        .write_tx(|tx| {
            let now = chrono::Utc::now().fixed_offset();
            let src_i = src.id.as_i64();
            let vt_i = vt.summary.id.as_i64();
            let lib_i = lib.id.as_i64();
            Box::pin(async move {
                let qp_id = marquee_db::entities::quality_profiles::Entity::find()
                    .one(tx)
                    .await?
                    .expect("bootstrapped profile")
                    .id;
                let user = users::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()),
                    username: Set("hook-user".to_string()),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let req = media_requests::ActiveModel {
                    user_id: Set(user.id),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(91001),
                    title: Set("Wrong Match".to_string()),
                    quality_profile_id: Set(qp_id),
                    status: Set("processing".to_string()),
                    source: Set("manual".to_string()),
                    monitor_future_seasons: Set(false),
                    media_item_id: Set(Some(src_i)),
                    version_target_id: Set(Some(vt_i)),
                    target_library_id: Set(Some(lib_i)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let list = import_lists::ActiveModel {
                    name: Set("Hook List".to_string()),
                    provider: Set("tmdb".to_string()),
                    enabled: Set(true),
                    action: Set("add_to_library".to_string()),
                    media_filter: Set("movie".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(false),
                    discover_sort_order: Set(0),
                    monitored: Set(true),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(100),
                    sync_interval_minutes: Set(60),
                    shared_with_users: Set(false),
                    sync_level: Set("remove_and_keep_files".to_string()),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_managed_targets::ActiveModel {
                    import_list_id: Set(list.id),
                    version_target_id: Set(vt_i),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(91001),
                    added_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((req.id, list.id))
            })
        })
        .await
        .unwrap();

    // 1. Merge hook syncs request metadata + returns RequestUpdated, and updates provenance TMDB ID.
    let merge_events = rt
        .db
        .write_tx(|tx| {
            let s = src.id;
            let d = dst.id;
            Box::pin(async move {
                let mut evs = RequestTargetLifecycleHook
                    .on_media_merged_tx(tx, s, d)
                    .await?;
                evs.extend(
                    ImportListTargetLifecycleHook
                        .on_media_merged_tx(tx, s, d)
                        .await?,
                );
                Ok::<_, CoreError>(evs)
            })
        })
        .await
        .unwrap();
    assert_eq!(merge_events.len(), 1, "expected RequestUpdated event on merge");

    let req_after_merge = media_requests::Entity::find_by_id(req_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(req_after_merge.media_item_id, Some(dst.id.as_i64()));
    assert_eq!(req_after_merge.tmdb_id, 92002);
    assert_eq!(req_after_merge.title, "Canonical Movie");

    let prov_after_merge =
        import_list_managed_targets::Entity::find_by_id((list_id, vt.summary.id.as_i64()))
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .unwrap();
    assert_eq!(prov_after_merge.tmdb_id, 92002);

    // 2. In-place rematch hook unlinks/fails mismatched processing request and detaches provenance.
    let rematch_events = rt
        .db
        .write_tx(|tx| {
            let d = dst.id;
            Box::pin(async move {
                let mut evs = RequestTargetLifecycleHook
                    .on_media_rematched_tx(tx, d, Some(93003), None)
                    .await?;
                evs.extend(
                    ImportListTargetLifecycleHook
                        .on_media_rematched_tx(tx, d, Some(93003), None)
                        .await?,
                );
                Ok::<_, CoreError>(evs)
            })
        })
        .await
        .unwrap();
    assert_eq!(rematch_events.len(), 1, "expected RequestUpdated event on rematch");

    let req_after_rematch = media_requests::Entity::find_by_id(req_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(req_after_rematch.status, "failed");
    assert_eq!(req_after_rematch.media_item_id, None);
    assert_eq!(req_after_rematch.version_target_id, None);

    let prov_after_rematch =
        import_list_managed_targets::Entity::find_by_id((list_id, vt.summary.id.as_i64()))
            .one(rt.db.read().conn())
            .await
            .unwrap();
    assert!(
        prov_after_rematch.is_none(),
        "manual rematch to different TMDB ID must detach stale import list provenance"
    );
}
