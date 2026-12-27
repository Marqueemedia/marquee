//! Unit tests for `ReadModelService` movie/series lookup, deduplication, and input validation.
//!
//! Exercises local-first matching, TVDB-to-TMDB fallthrough, case-insensitive IMDb normalization,
//! and positive ID bounds. Does *not* test live external APIs.

use std::sync::Arc;

use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaType, SeriesType};
use marquee_integrations::http::HttpClientFactory;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::catalog::{CatalogService, UpsertMovieInput, UpsertSeriesInput};
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::read_models::ReadModelService;
use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};

#[tokio::test]
async fn lookup_validates_positive_ids_and_term_length() {
    assert!(validate_lookup_inputs(None, None, Some(0), None).is_err());
    assert!(validate_lookup_inputs(None, Some(-5), None, None).is_err());
    assert!(validate_lookup_inputs(Some(&"a".repeat(257)), None, None, None).is_err());
    assert!(validate_lookup_inputs(Some("ok"), Some(1), Some(2), Some("tt1234567")).is_ok());
}

#[tokio::test]
async fn lookup_falls_through_on_tvdb_none_and_deduplicates_by_tvdb_and_imdb() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/find/99999"))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": []
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/tv"))
        .and(query_param("query", "fallback show"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "id": 4444,
                "name": "Fallback Show",
                "first_air_date": "2024-01-01"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/find/12345"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": [{
                "id": 7777,
                "name": "Local Tvdb Show",
                "first_air_date": "2022-05-01"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/find/tt1111111"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [{
                "id": 8888,
                "title": "Local Imdb Movie",
                "release_date": "2021-03-01"
            }],
            "tv_results": []
        })))
        .mount(&server)
        .await;

    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:")
        .await
        .unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let config = ConfigStore::new(db.clone(), key);
    let http = HttpClientFactory::new_default();
    let settings = SettingsService::new(config, http.clone());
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

    let catalog = CatalogService::new(db.clone(), EventBus::new());
    let local_show = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Local Tvdb Show".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(ExternalIdProvider::Tvdb, "12345".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();
    let local_movie = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Local Imdb Movie".to_string(),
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
            external_ids: vec![(ExternalIdProvider::Imdb, "tt1111111".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    let rm = ReadModelService::new(db, settings);

    let fell_through = rm
        .lookup_series(Some("Fallback Show"), Some(99999), None, None)
        .await
        .unwrap();
    assert_eq!(fell_through.len(), 1);
    assert_eq!(fell_through[0].tmdb_id, Some(4444));

    let tvdb_dedup = rm
        .lookup_series(None, Some(12345), None, None)
        .await
        .unwrap();
    assert_eq!(tvdb_dedup.len(), 1);
    assert_eq!(tvdb_dedup[0].local_media_item_id, Some(local_show.id));

    let imdb_dedup = rm
        .lookup_movies(None, None, Some("TT1111111"))
        .await
        .unwrap();
    assert_eq!(imdb_dedup.len(), 1);
    assert_eq!(imdb_dedup[0].local_media_item_id, Some(local_movie.id));
}
