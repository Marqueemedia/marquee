//! Unit tests for credits sync, people search/detail, and library-visibility redaction.
//!
//! Exercises `search_people`, `list_library_people`, `get_person_detail`, and
//! `get_person_detail_for_actor(_, false)`. Does *not* test live external APIs.

use std::sync::Arc;

use marquee_domain::{
    ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, ScanProfileMode, SourceKind,
};
use marquee_integrations::http::HttpClientFactory;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::catalog::{CatalogService, UpsertMovieInput};
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::libraries::{CreateLibraryInput, LibraryService};
use crate::quality::QualityService;
use crate::read_models::{LibraryBrowseQuery, ReadModelService};
use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};
use crate::targets::{CreateVersionTargetInput, TargetService};

#[tokio::test]
async fn credits_sync_person_search_detail_and_library_browse_filter() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/movie/693134"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 693134,
            "title": "Dune: Part Two",
            "release_date": "2024-02-27",
            "status": "Released",
            "runtime": 166,
            "credits": {
                "cast": [
                    { "id": 1190668, "name": "Timothée Chalamet", "character": "Paul Atreides", "order": 0, "profile_path": "/tim.jpg" },
                    { "id": 505710, "name": "Zendaya", "character": "Chani", "order": 1, "profile_path": "/zen.jpg" }
                ],
                "crew": [
                    { "id": 137427, "name": "Denis Villeneuve", "department": "Directing", "job": "Director", "profile_path": "/dv.jpg" },
                    { "id": 137427, "name": "Denis Villeneuve", "department": "Writing", "job": "Screenplay", "profile_path": "/dv.jpg" },
                    { "id": 947, "name": "Hans Zimmer", "department": "Sound", "job": "Original Music Composer", "profile_path": "/hz.jpg" },
                    { "id": 9999, "name": "Exec One", "department": "Production", "job": "Executive Producer" }
                ]
            }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/person"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [
                {
                    "id": 137427,
                    "name": "Denis Villeneuve",
                    "profile_path": "/dv.jpg",
                    "known_for_department": "Directing",
                    "popularity": 55.0,
                    "known_for": [{ "title": "Dune: Part Two" }, { "title": "Arrival" }]
                },
                {
                    "id": 525,
                    "name": "Christopher Nolan",
                    "profile_path": "/cn.jpg",
                    "known_for_department": "Directing",
                    "popularity": 80.0,
                    "known_for": [{ "title": "Oppenheimer" }]
                }
            ]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/person/137427"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 137427,
            "name": "Denis Villeneuve",
            "biography": "Canadian filmmaker.",
            "birthday": "1967-10-03",
            "known_for_department": "Directing",
            "profile_path": "/dv.jpg",
            "external_ids": { "imdb_id": "nm0898288" },
            "combined_credits": {
                "cast": [],
                "crew": [
                    { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "department": "Directing", "job": "Director", "popularity": 95.0 },
                    { "id": 329865, "media_type": "movie", "title": "Arrival", "release_date": "2016-11-10", "department": "Directing", "job": "Director", "popularity": 70.0 }
                ]
            }
        })))
        .mount(&server)
        .await;

    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:")
        .await
        .unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let config = ConfigStore::new(db.clone(), key);
    let http = HttpClientFactory::new_default();
    let settings = SettingsService::new(config.clone(), http.clone());
    settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: server.uri(),
                ..Default::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("test-key".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    let events = EventBus::new();
    let libraries = LibraryService::new(db.clone());
    let lib = libraries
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
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec!["/movies".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let root_folder_id = lib.root_folders[0].id;

    let catalog = CatalogService::new(db.clone(), events.clone());
    let quality = QualityService::new(db.clone());
    let targets = TargetService::new(db.clone(), quality, config, events);

    let movie = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Dune: Part Two".to_string(),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "693134".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    let other_movie = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Unrelated Film".to_string(),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "111111".to_string())],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();

    for mid in [movie.id, other_movie.id] {
        targets
            .create_target(CreateVersionTargetInput {
                media_item_id: mid,
                library_id: lib.id,
                root_folder_id,
                folder_path: format!("/movies/item-{}", mid.as_i64()),
                label: "Default".to_string(),
                quality_profile_id: None,
                monitored: true,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                monitor_preset: MonitorPreset::All,
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: None,
                preferred_language: None,
                source_kind: SourceKind::Manual,
                tag_ids: vec![],
                inherit_library_defaults: false,
                inherit_library_default_tags: None,
            })
            .await
            .unwrap();
    }

    let tmdb = settings.tmdb_client().await.unwrap();
    let refreshed = catalog
        .refresh_metadata_with_tmdb(movie.id, &tmdb, None)
        .await
        .unwrap();
    assert_eq!(refreshed.credits.len(), 4);
    let dv = refreshed
        .credits
        .iter()
        .find(|c| c.tmdb_person_id == 137427)
        .expect("Denis Villeneuve synced");
    assert_eq!(dv.credit_type, "crew");
    assert_eq!(dv.job.as_deref(), Some("Director · Screenplay"));

    let rm = ReadModelService::new(db, settings);

    let lib_people = rm
        .list_library_people(Some(lib.id), None, 20)
        .await
        .unwrap();
    assert_eq!(lib_people.len(), 4);
    assert!(
        lib_people
            .iter()
            .any(|p| p.tmdb_id == 137427 && p.media_count == 1)
    );

    let browse_res = rm
        .browse(LibraryBrowseQuery {
            library_id: Some(lib.id),
            person_id: Some(dv.person_id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(browse_res.total, 1);
    assert_eq!(browse_res.items[0].media_item_id, movie.id);

    let search_res = rm.search_people("Denis", 10).await.unwrap();
    let dv_hit = search_res
        .iter()
        .find(|p| p.tmdb_id == 137427)
        .expect("Denis in search");
    assert_eq!(dv_hit.library_count, 1);
    assert_eq!(dv_hit.person_id, Some(dv.person_id));

    let detail = rm.get_person_detail(137427).await.unwrap();
    assert_eq!(detail.in_library_count, 1);
    assert_eq!(detail.total_credits_count, 2);
    let dune_credit = detail.credits.iter().find(|c| c.tmdb_id == 693134).unwrap();
    assert!(dune_credit.in_library);
    assert_eq!(dune_credit.media_item_id, Some(movie.id));
    let arrival_credit = detail.credits.iter().find(|c| c.tmdb_id == 329865).unwrap();
    assert!(!arrival_credit.in_library);
    assert_eq!(arrival_credit.media_item_id, None);

    // Without library.view, internal library metadata is redacted while in_library stays intact.
    let redacted = rm.get_person_detail_for_actor(137427, false).await.unwrap();
    let dune_redacted = redacted
        .credits
        .iter()
        .find(|c| c.tmdb_id == 693134)
        .unwrap();
    assert!(dune_redacted.in_library);
    assert_eq!(dune_redacted.media_item_id, None);
    assert_eq!(dune_redacted.library_id, None);
    assert_eq!(dune_redacted.monitored, None);
}
