//! Unit tests for the TMDB import list provider (`tmdb::mod` and `tmdb::config`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::http::HttpClientFactory;
use crate::metadata::TmdbPreferences;
use crate::resilience::HttpResilience;

use super::*;

#[test]
fn parses_tmdb_urls_and_validates_chart_scope() {
    assert_eq!(
        parse_tmdb_numeric_target("https://www.themoviedb.org/list/8256478-oscar-winners", "list")
            .unwrap(),
        8256478
    );
    assert_eq!(
        parse_tmdb_numeric_target("https://themoviedb.org/company/41077-a24", "company").unwrap(),
        41077
    );
    assert_eq!(
        parse_tmdb_numeric_target(
            "https://www.themoviedb.org/person/137427-denis-villeneuve",
            "person"
        )
        .unwrap(),
        137427
    );
    assert!(parse_tmdb_numeric_target("https://evil.example/list/123", "list").is_err());

    let bad_chart = TmdbImportConfig {
        list_kind: TmdbImportListKind::Upcoming,
        media_scope: TmdbMediaScope::Tv,
        ..Default::default()
    };
    assert!(bad_chart.validate().is_err());
}

#[tokio::test]
async fn tmdb_list_pagination_and_person_role_filtering() {
    let srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/list/42"))
        .and(query_param("language", "en-US"))
        .and(query_param_is_missing("page"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "42",
            "page": 1,
            "total_pages": 2,
            "items": [
                { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31", "vote_average": 8.2 }
            ]
        })))
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/list/42"))
        .and(query_param("language", "en-US"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "42",
            "page": 2,
            "total_pages": 2,
            "items": [
                { "id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20", "vote_average": 8.9 }
            ]
        })))
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/person/137427"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 137427,
            "name": "Denis Villeneuve",
            "combined_credits": {
                "cast": [
                    { "id": 111, "media_type": "movie", "title": "Cameo Doc", "popularity": 10.0 }
                ],
                "crew": [
                    { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "job": "Director", "popularity": 95.0, "vote_average": 8.3 }
                ]
            }
        })))
        .mount(&srv)
        .await;

    let client = TmdbClient::new_relay(
        HttpClientFactory::new_default(),
        srv.uri(),
        TmdbPreferences::default(),
    )
    .unwrap()
    .with_resilience(HttpResilience::new());

    let list_provider = TmdbImportListProvider::new(
        client.clone(),
        TmdbImportConfig {
            list_kind: TmdbImportListKind::List,
            url: Some("https://www.themoviedb.org/list/42-favorites".to_string()),
            limit: 10,
            ..Default::default()
        },
    );
    let res = list_provider.fetch_items(10).await.unwrap();
    let items = res.items;
    assert!(!res.truncated);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].tmdb_id, Some(603));
    assert_eq!(items[0].media_type, MediaType::Movie);
    assert_eq!(items[1].tmdb_id, Some(1396));
    assert_eq!(items[1].media_type, MediaType::Series);

    let person_provider = TmdbImportListProvider::new(
        client,
        TmdbImportConfig {
            list_kind: TmdbImportListKind::Person,
            person_id: Some(137427),
            media_scope: TmdbMediaScope::Movie,
            person_role: TmdbPersonRole::Crew,
            limit: 10,
            ..Default::default()
        },
    );
    let directed = person_provider.fetch_items(10).await.unwrap().items;
    assert_eq!(directed.len(), 1);
    assert_eq!(directed[0].tmdb_id, Some(693134));
    assert!((directed[0].score.unwrap() - 83.0).abs() < 0.01);
}

#[tokio::test]
async fn tmdb_company_and_popular_interleave_and_handle_429_retry_after() {
    let srv = MockServer::start().await;

    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = attempts.clone();
    Mock::given(method("GET"))
        .and(path("/discover/movie"))
        .and(query_param("with_companies", "41077"))
        .respond_with(move |_req: &wiremock::Request| {
            if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(429).insert_header("Retry-After", "0")
            } else {
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "page": 1,
                    "total_pages": 1,
                    "results": [
                        { "id": 545611, "title": "Everything Everywhere All at Once", "release_date": "2022-03-24", "vote_average": 7.8 }
                    ]
                }))
            }
        })
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/discover/tv"))
        .and(query_param("with_companies", "41077"))
        .and(query_param_is_missing("page"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "page": 1, "total_pages": 2,
            "results": [
                { "id": 154385, "name": "Beef", "first_air_date": "2023-04-06", "vote_average": 8.0 },
                { "id": 154385, "name": "Beef", "first_air_date": "2023-04-06", "vote_average": 8.0 },
                { "id": 200001, "name": "Show Two", "first_air_date": "2024-01-01", "vote_average": 7.5 }
            ]
        })))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/discover/tv"))
        .and(query_param("with_companies", "41077"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "page": 2, "total_pages": 2,
            "results": [
                { "id": 200002, "name": "Show Three", "first_air_date": "2024-05-01", "vote_average": 7.9 }
            ]
        })))
        .mount(&srv)
        .await;

    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(1),
        Duration::from_millis(50),
        2,
    );
    let client = TmdbClient::new_relay(
        HttpClientFactory::new_default(),
        srv.uri(),
        TmdbPreferences::default(),
    )
    .unwrap()
    .with_resilience(resilience);

    let provider = TmdbImportListProvider::new(
        client,
        TmdbImportConfig {
            list_kind: TmdbImportListKind::Company,
            company_id: Some(41077),
            media_scope: TmdbMediaScope::All,
            limit: 4,
            ..Default::default()
        },
    );
    let items = provider.fetch_items(4).await.unwrap().items;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        items.len(),
        4,
        "TV bucket must expand to backfill short movie bucket"
    );
    assert_eq!(items[0].media_type, MediaType::Movie);
    assert_eq!(items[1].media_type, MediaType::Series);
    assert_eq!(items[3].tmdb_id, Some(200002));

    let mirror_calls = Arc::new(AtomicUsize::new(0));
    let mirror_calls_c = mirror_calls.clone();
    Mock::given(method("GET"))
        .and(path("/list/777"))
        .respond_with(move |_req: &wiremock::Request| {
            mirror_calls_c.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "777", "page": 1, "total_pages": 10,
                "items": [{ "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31" }]
            }))
        })
        .mount(&srv)
        .await;
    let mirror_provider = TmdbImportListProvider::new(
        TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            srv.uri(),
            TmdbPreferences::default(),
        )
        .unwrap(),
        TmdbImportConfig {
            list_kind: TmdbImportListKind::List,
            list_id: Some(777),
            limit: 50,
            ..Default::default()
        },
    );
    let mirror_items = mirror_provider.fetch_items(50).await.unwrap().items;
    assert_eq!(mirror_items.len(), 1);
    assert!(mirror_calls.load(Ordering::SeqCst) <= 2);
}
