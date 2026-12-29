//! Unit tests for the TMDB v3/v4 metadata client and normalization helpers.
//!
//! Covers status normalization, relay mode, conditional ETags, and search/detail parsing.
//! Does *not* own production TMDB logic (`tmdb::mod`, `tmdb::{movies,tv,discover,v4}`).
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn normalize_status_maps_pilot_to_announced_and_unknown_to_unknown() {
        assert_eq!(normalize_status(Some("Released")), "released");
        assert_eq!(normalize_status(Some("Pilot")), "announced");
        assert_eq!(normalize_status(Some("Planned")), "announced");
        assert_eq!(normalize_status(Some("Returning Series")), "continuing");
        assert_eq!(normalize_status(Some("Canceled")), "ended");
        assert_eq!(normalize_status(Some("SomeFutureStatus")), "unknown");
        assert_eq!(normalize_status(None), "unknown");
    }

    #[tokio::test]
    async fn tv_season_episodes_treats_404_as_empty_and_parses_original_titles() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/tv/100/season/99"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/55"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 55,
                "title": "Spirited Away",
                "original_title": "千と千尋の神隠し",
                "release_date": "2001-07-20",
                "status": "Released",
                "original_language": "ja",
                "runtime": 125
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tv/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 100,
                "name": "Frieren: Beyond Journey's End",
                "original_name": "葬送のフリーレン",
                "first_air_date": "2023-09-29",
                "status": "Pilot",
                "original_language": "ja"
            })))
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "test-v3-key",
            TmdbPreferences::default(),
        )
        .unwrap();

        let eps = client.tv_season_episodes(100, 99).await.unwrap();
        assert!(eps.is_empty());

        let movie = client.movie_details(55).await.unwrap();
        assert_eq!(movie.original_title.as_deref(), Some("千と千尋の神隠し"));

        let tv = client.tv_details(100).await.unwrap();
        assert_eq!(tv.original_name.as_deref(), Some("葬送のフリーレン"));
        assert_eq!(tv.status, "announced");
    }

    #[tokio::test]
    async fn parses_movie_and_tv_credits_and_person_endpoints() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/movie/693134"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 693134,
                "title": "Dune: Part Two",
                "release_date": "2024-02-27",
                "status": "Released",
                "credits": {
                    "cast": [
                        { "id": 1190668, "name": "Timothée Chalamet", "character": "Paul Atreides", "order": 0, "profile_path": "/tim.jpg" },
                        { "id": 505710, "name": "Zendaya", "character": "Chani", "order": 1, "profile_path": "/zen.jpg" }
                    ],
                    "crew": [
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Directing", "job": "Director", "profile_path": "/dv.jpg" },
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Writing", "job": "Screenplay", "profile_path": "/dv.jpg" },
                        { "id": 947, "name": "Hans Zimmer", "department": "Sound", "job": "Original Music Composer", "profile_path": "/hz.jpg" },
                        { "id": 999999, "name": "Ignored Exec", "department": "Production", "job": "Executive Producer" }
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
                        "popularity": 42.5,
                        "known_for": [{ "title": "Dune" }, { "title": "Arrival" }]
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
                        { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "department": "Writing", "job": "Screenplay", "popularity": 95.0 }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "test-v3-key",
            TmdbPreferences::default(),
        )
        .unwrap();

        let movie = client.movie_details(693134).await.unwrap();
        assert_eq!(movie.credits.len(), 4);
        assert_eq!(movie.credits[0].name, "Timothée Chalamet");
        assert_eq!(movie.credits[0].credit_type, "cast");
        assert_eq!(movie.credits[2].name, "Denis Villeneuve");
        assert_eq!(
            movie.credits[2].job.as_deref(),
            Some("Director · Screenplay")
        );
        assert_eq!(movie.credits[3].name, "Hans Zimmer");
        assert_eq!(movie.credits[3].job.as_deref(), Some("Composer"));

        let people = client.search_person("Denis").await.unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].known_for_titles, vec!["Dune", "Arrival"]);

        let person = client.person_details(137427).await.unwrap().unwrap();
        assert_eq!(person.imdb_id.as_deref(), Some("nm0898288"));
        assert_eq!(person.credits.len(), 1);
        assert_eq!(
            person.credits[0].job.as_deref(),
            Some("Director · Screenplay")
        );
    }

    #[test]
    fn compact_search_fallback_collapses_compound_queries_only() {
        assert_eq!(
            compact_search_fallback("super kitties").as_deref(),
            Some("superkitties")
        );
        assert_eq!(
            compact_search_fallback("Spider-Man").as_deref(),
            Some("spiderman")
        );
        assert_eq!(compact_search_fallback("SuperKitties"), None);
        assert_eq!(compact_search_fallback("a b"), None);
        assert_eq!(normalize_compact_title("SuperKitties!"), "superkitties");
    }

    #[tokio::test]
    async fn tv_runtime_fallback_discover_route_params_and_configuration_error_guard() {
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        // 1. TV series with empty `episode_run_time` falls back to `last_episode_to_air.runtime`.
        Mock::given(method("GET"))
            .and(path("/tv/200"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 200,
                "name": "Streaming Show",
                "first_air_date": "2024-05-01",
                "status": "Returning Series",
                "episode_run_time": [],
                "last_episode_to_air": { "runtime": 52 }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. `/trending/all/week` page 1 omits default `page=1` and unsupported `region`/`include_adult`.
        Mock::given(method("GET"))
            .and(path("/trending/all/week"))
            .and(header("accept", "application/json"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("region"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 1, "media_type": "movie", "title": "Trending Hit", "popularity": 100.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 3. `/movie/upcoming` page 2 sends `page=2` and `region`, omits `include_adult`.
        Mock::given(method("GET"))
            .and(path("/movie/upcoming"))
            .and(query_param("page", "2"))
            .and(query_param("region", "US"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 2, "title": "Upcoming Hit", "popularity": 50.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 4. `theaters` shelf sends `with_release_type=2|3` and omits default `include_adult=false` & `page=1`.
        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("with_release_type", "2|3"))
            .and(query_param("region", "US"))
            .and(query_param_is_missing("include_adult"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 3, "title": "Theater Hit", "popularity": 75.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 5. `/configuration` returning `{"success": false}` is rejected even on HTTP 200.
        Mock::given(method("GET"))
            .and(path("/configuration"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "success": false,
                "status_code": 7,
                "status_message": "Invalid API key"
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences {
                language: "en_us".to_string(),
                region: "us".to_string(),
                include_adult: false,
            },
        )
        .unwrap();

        let tv = relay.tv_details(200).await.unwrap();
        assert_eq!(tv.runtime_mins, Some(52));

        let trending = relay.fetch_discover_shelf("trending", 1).await.unwrap();
        assert_eq!(trending.len(), 1);
        assert_eq!(trending[0].title, "Trending Hit");

        let upcoming = relay.fetch_discover_shelf("upcoming", 2).await.unwrap();
        assert_eq!(upcoming.len(), 1);

        let theaters = relay.fetch_discover_shelf("theaters", 1).await.unwrap();
        assert_eq!(theaters.len(), 1);

        assert!(relay.test_connection().await.is_err());

        // Verify exact alphabetical wire ordering, normalized BCP-47/region casing, and gzip Accept-Encoding.
        let received = server.received_requests().await.unwrap();
        let tv_req = received.iter().find(|r| r.url.path() == "/tv/200").unwrap();
        assert_eq!(
            tv_req.url.query(),
            Some(
                "append_to_response=aggregate_credits%2Calternative_titles%2Ccontent_ratings%2Cexternal_ids&language=en-US"
            )
        );
        assert!(
            tv_req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"))
        );

        let upcoming_req = received
            .iter()
            .find(|r| r.url.path() == "/movie/upcoming")
            .unwrap();
        assert_eq!(
            upcoming_req.url.query(),
            Some("language=en-US&page=2&region=US")
        );

        // Verify BCP-47 script/region casing and search query whitespace/lowercasing helpers.
        assert_eq!(normalize_bcp47_language("pt_br"), "pt-BR");
        assert_eq!(normalize_bcp47_language("zh-hant-tw"), "zh-Hant-TW");
        assert_eq!(normalize_bcp47_language("FR"), "fr");
        assert_eq!(normalize_region_code("gb"), "GB");
        assert_eq!(normalize_search_query("  Breaking   Bad  "), "breaking bad");
    }

    #[tokio::test]
    async fn conditional_etag_revalidation_discover_page_clamp_and_private_relay_bearer_token() {
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        // 1. Conditional 304 when matching If-None-Match is sent with private relay Bearer token.
        Mock::given(method("GET"))
            .and(path("/movie/603"))
            .and(header("authorization", "Bearer private-relay-token"))
            .and(header("if-none-match", "W/\"1734795000-4821\""))
            .and(query_param_is_missing("api_key"))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        // 2. Initial 200 OK returns weak ETag.
        Mock::given(method("GET"))
            .and(path("/movie/603"))
            .and(header("authorization", "Bearer private-relay-token"))
            .and(query_param_is_missing("api_key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"1734795000-4821\"")
                    .set_body_json(serde_json::json!({
                        "id": 603,
                        "title": "The Matrix",
                        "release_date": "1999-03-31",
                        "status": "Released"
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // 3. Discover page > 100 is clamped to 100 (matching relay cache bound).
        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("page", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{ "id": 603, "title": "The Matrix", "popularity": 99.0 }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 4. Keyless public relay (no bearer token) sends zero Authorization header.
        Mock::given(method("GET"))
            .and(path("/configuration"))
            .and(wiremock::matchers::header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "images": { "secure_base_url": "https://image.tmdb.org/t/p/" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let private_relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap()
        .with_relay_bearer_token(Some(SecretString::from("private-relay-token".to_string())));

        let first = private_relay
            .movie_details_conditional(603, None)
            .await
            .unwrap();
        let captured_etag = match first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.title, "The Matrix");
                etag.expect("weak etag should be captured")
            }
            ConditionalFetch::NotModified => panic!("expected 200 Modified on first fetch"),
        };
        assert_eq!(captured_etag, "W/\"1734795000-4821\"");

        let second = private_relay
            .movie_details_conditional(603, Some(&captured_etag))
            .await
            .unwrap();
        assert!(matches!(second, ConditionalFetch::NotModified));

        let clamped = private_relay
            .fetch_discover_shelf("digital", 250)
            .await
            .unwrap();
        assert_eq!(clamped.len(), 1);

        let public_relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap();
        public_relay.test_connection().await.unwrap();

        let requests = server.received_requests().await.unwrap();
        let cfg_req = requests
            .iter()
            .find(|r| r.url.path() == "/configuration")
            .unwrap();
        assert!(
            !cfg_req.headers.contains_key("authorization"),
            "public keyless relay must not send Authorization header"
        );
    }

    #[tokio::test]
    async fn list_chart_and_discover_filter_endpoints_use_canonical_relay_params() {
        use marquee_domain::MediaType;
        use wiremock::matchers::{header, query_param, query_param_is_missing};

        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/list/8256478"))
            .and(header("accept", "application/json"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "8256478",
                "page": 1,
                "total_pages": 2,
                "items": [
                    { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31", "vote_average": 8.2 },
                    { "id": 1396, "media_type": "tv", "name": "Breaking Bad", "first_air_date": "2008-01-20", "vote_average": 8.9 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/tv/on_the_air"))
            .and(query_param("language", "en-US"))
            .and(query_param("page", "2"))
            .and(query_param_is_missing("region"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 2,
                "total_pages": 3,
                "results": [
                    { "id": 95396, "name": "Severance", "first_air_date": "2022-02-18", "vote_average": 8.4 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/discover/movie"))
            .and(query_param("language", "en-US"))
            .and(query_param("sort_by", "popularity.desc"))
            .and(query_param("with_companies", "41077"))
            .and(query_param_is_missing("page"))
            .and(query_param_is_missing("include_adult"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "page": 1,
                "total_pages": 1,
                "results": [
                    { "id": 545611, "title": "Everything Everywhere All at Once", "release_date": "2022-03-24", "vote_average": 7.8 }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TmdbPreferences::default(),
        )
        .unwrap();

        let list_page = relay.fetch_list_page(8256478, 1).await.unwrap();
        assert_eq!(list_page.total_pages, 2);
        assert_eq!(list_page.items.len(), 2);
        assert_eq!(list_page.items[0].media_type, "movies");
        assert_eq!(list_page.items[1].media_type, "tv");

        let tv_chart = relay
            .fetch_chart_page(MediaType::Series, "on_the_air", 2)
            .await
            .unwrap();
        assert_eq!(tv_chart.page, 2);
        assert_eq!(tv_chart.items[0].tmdb_id, 95396);

        let company = relay
            .discover_by_filter_page(MediaType::Movie, "with_companies", 41077, 1)
            .await
            .unwrap();
        assert_eq!(company.items.len(), 1);
        assert_eq!(company.items[0].tmdb_id, 545611);

        let received = server.received_requests().await.unwrap();
        let discover_req = received
            .iter()
            .find(|r| r.url.path() == "/discover/movie")
            .unwrap();
        assert_eq!(
            discover_req.url.query(),
            Some("language=en-US&sort_by=popularity.desc&with_companies=41077")
        );

        // Legacy TMDB v3 `/list/{id}` responses omitting `total_pages` fall back to `item_count`,
        // using 20/page on page 1 and halting on partial final pages (page > 1 && len < 20).
        Mock::given(method("GET"))
            .and(path("/list/999"))
            .and(query_param("language", "en-US"))
            .and(query_param_is_missing("page"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "999",
                "item_count": 45,
                "items": [
                    { "id": 603, "media_type": "movie", "title": "The Matrix", "release_date": "1999-03-31" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/list/999"))
            .and(query_param("language", "en-US"))
            .and(query_param("page", "3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "999",
                "page": 3,
                "item_count": 45,
                "items": [
                    { "id": 604, "media_type": "movie", "title": "The Matrix Reloaded", "release_date": "2003-05-15" }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let legacy_p1 = relay.fetch_list_page(999, 1).await.unwrap();
        assert_eq!(legacy_p1.total_pages, 3);
        let legacy_p3 = relay.fetch_list_page(999, 3).await.unwrap();
        assert_eq!(
            legacy_p3.total_pages, 3,
            "partial final page (<20 items) must terminate at page_num instead of overestimating"
        );
    }

    #[tokio::test]
    async fn direct_mode_requests_images_and_picks_best_raster_clearlogo() {
        use wiremock::matchers::query_param;

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/27205"))
            .and(query_param(
                "append_to_response",
                "alternative_titles,credits,external_ids,images,release_dates,videos",
            ))
            .and(query_param("include_image_language", "en,null"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 27205,
                "title": "Inception",
                "status": "Released",
                "popularity": 88.5,
                "production_companies": [{ "name": "Syncopy" }],
                "videos": {
                    "results": [
                        { "site": "YouTube", "type": "Trailer", "official": true, "key": "YoHD9XEInc0" }
                    ]
                },
                "images": {
                    "logos": [
                        { "file_path": "/vector.svg", "iso_639_1": "en", "vote_average": 10.0, "vote_count": 99 },
                        { "file_path": "/low.png", "iso_639_1": "en", "vote_average": 3.0, "vote_count": 2 },
                        { "file_path": "/best.png", "iso_639_1": "en", "vote_average": 8.5, "vote_count": 12 },
                        { "file_path": "/neutral.png", "iso_639_1": null, "vote_average": 9.9, "vote_count": 50 }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = TmdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "test-v3-key",
            TmdbPreferences::default(),
        )
        .unwrap();
        let details = client.movie_details(27205).await.unwrap();
        assert_eq!(
            details.clearlogo_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/best.png")
        );
        assert_eq!(details.studio.as_deref(), Some("Syncopy"));
        assert_eq!(details.popularity, Some(88.5));
        assert_eq!(details.youtube_trailer_id.as_deref(), Some("YoHD9XEInc0"));
    }
