//! Unit tests for the TVDB v4 metadata client and conditional episode/update fetching.
//!
//! Covers JWT auth/refresh, relay mode, language fallback, artwork selection, and `/updates`.
//! Does *not* own production TVDB logic (`tvdb::mod`, `tvdb::{series,episodes,search,dto}`).
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn series_episodes_in_language_uses_lang_path_and_falls_back_on_404() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "token": "jwt-test-token" }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/100/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 1001,
                        "name": "The Journey's End",
                        "aired": "2023-09-29",
                        "runtime": 25,
                        "seasonNumber": 1,
                        "number": 1,
                        "absoluteNumber": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/200/episodes/default/eng"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/200/episodes/default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [{
                        "id": 2001,
                        "name": "Fallback Native Title",
                        "aired": "2024-01-01",
                        "seasonNumber": 1,
                        "number": 1
                    }]
                },
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        let client = TvdbClient::new(
            HttpClientFactory::new_default(),
            server.uri(),
            "tvdb-api-key",
            None,
        )
        .unwrap();

        let eng_eps = client
            .series_episodes_in_language(100, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(eng_eps.len(), 1);
        assert_eq!(eng_eps[0].title.as_deref(), Some("The Journey's End"));

        let fallback_eps = client
            .series_episodes_in_language(200, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(fallback_eps.len(), 1);
        assert_eq!(
            fallback_eps[0].title.as_deref(),
            Some("Fallback Native Title")
        );
    }

    #[tokio::test]
    async fn keyless_relay_skips_login_and_parses_rich_extended_search_and_updates() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/languages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "id": "eng", "name": "English" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/424536/extended"))
            .and(query_param("meta", "translations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "id": 424536,
                    "name": "葬送のフリーレン",
                    "overview": "Japanese overview",
                    "firstAired": "2023-09-29",
                    "averageRuntime": 24,
                    "originalLanguage": "jpn",
                    "originalCountry": "jpn",
                    "image": "/banners/v4/series/424536/posters/default.jpg",
                    "status": { "name": "Continuing" },
                    "latestNetwork": { "name": "Nippon TV" },
                    "airsDays": { "friday": true },
                    "airsTime": "23:00",
                    "genres": [{ "name": "Animation" }, { "name": "Fantasy" }],
                    "contentRatings": [
                        { "name": "TV-14", "country": "usa" },
                        { "name": "12", "country": "deu" }
                    ],
                    "translations": {
                        "nameTranslations": [
                            { "language": "eng", "name": "Frieren: Beyond Journey's End", "isPrimary": true },
                            { "language": "deu", "name": "Frieren – Nach dem Ende der Reise" }
                        ],
                        "overviewTranslations": [
                            { "language": "eng", "overview": "An elf mage reflects on mortality." }
                        ]
                    },
                    "artworks": [
                        { "type": 2, "language": "eng", "score": 100.0, "image": "https://artworks.thetvdb.com/posters/eng.jpg" },
                        { "type": 3, "language": null, "score": 95.0, "image": "/banners/fanart/bg.jpg" },
                        { "type": 7, "seasonId": 7001, "language": "eng", "score": 80.0, "image": "https://artworks.thetvdb.com/seasons/s1.jpg" }
                    ],
                    "remoteIds": [
                        { "id": "tt22248376", "type": 2, "sourceName": "IMDB" },
                        { "id": "209867", "type": 12, "sourceName": "TheMovieDB.com" }
                    ],
                    "seasons": [
                        { "id": 7001, "number": 1, "name": "Season 1", "type": { "type": "official" } }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("query", "frieren"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "tvdb_id": "424536",
                    "name": "葬送のフリーレン",
                    "translations": { "eng": "Frieren: Beyond Journey's End" },
                    "overviews": { "eng": "An elf mage reflects." },
                    "year": "2023",
                    "image_url": "https://artworks.thetvdb.com/posters/eng.jpg",
                    "remote_ids": [{ "id": "tt22248376", "type": 2, "sourceName": "IMDB" }]
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/remoteid/tt22248376"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "series": { "id": 424536, "name": "Frieren", "firstAired": "2023-09-29" } }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/updates"))
            .and(query_param("since", "1700000000"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "entityType": "series", "recordId": 424536, "method": "update", "timeStamp": 1700000500 }],
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Keyless relay refuses direct api4.thetvdb.com.
        assert!(
            TvdbClient::new_relay(
                HttpClientFactory::new_default(),
                DEFAULT_TVDB_BASE_URL,
                TvdbPreferences::default(),
            )
            .is_err()
        );

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();
        assert!(relay.is_relay());

        let test = relay.test_connection().await.unwrap();
        assert_eq!(test.mode, "relay");

        let ext = relay.series_extended(424536).await.unwrap().unwrap();
        assert_eq!(ext.name, "Frieren: Beyond Journey's End");
        assert_eq!(ext.original_name.as_deref(), Some("葬送のフリーレン"));
        assert_eq!(
            ext.overview.as_deref(),
            Some("An elf mage reflects on mortality.")
        );
        assert_eq!(ext.network_name.as_deref(), Some("Nippon TV"));
        assert_eq!(ext.runtime_mins, Some(24));
        assert_eq!(ext.content_rating.as_deref(), Some("TV-14"));
        assert_eq!(ext.genres, vec!["Animation", "Fantasy"]);
        assert_eq!(ext.airs_days, vec!["friday"]);
        assert_eq!(ext.airs_time.as_deref(), Some("23:00"));
        assert_eq!(
            ext.poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/posters/eng.jpg")
        );
        assert_eq!(
            ext.backdrop_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/fanart/bg.jpg")
        );
        assert_eq!(ext.imdb_id.as_deref(), Some("tt22248376"));
        assert_eq!(ext.tmdb_id, Some(209867));
        assert_eq!(ext.seasons.len(), 1);
        assert_eq!(
            ext.seasons[0].poster_url.as_deref(),
            Some("https://artworks.thetvdb.com/seasons/s1.jpg")
        );

        let hits = relay.search_series("Frieren", None).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].tvdb_id, 424536);
        assert_eq!(hits[0].name, "Frieren: Beyond Journey's End");

        let by_imdb = relay
            .find_series_by_remote_id("tt22248376")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_imdb.tvdb_id, 424536);

        let updates = relay.series_updates(1_700_000_000, 2).await.unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].record_id, 424536);
        assert_eq!(ext.status.as_deref(), Some("continuing"));
    }

    #[tokio::test]
    async fn canonicalizes_tvdb_query_order_lowercase_search_gzip_and_episode_updates() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("query", "breaking bad"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "tvdb_id": "81189", "name": "Breaking Bad" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/updates"))
            .and(query_param("page", "0"))
            .and(query_param("since", "1700000400"))
            .and(query_param("type", "episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "entityType": "episodes",
                    "recordId": 99901,
                    "seriesId": 81189,
                    "methodInt": 1,
                    "timeStamp": 1700000500
                }],
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let hits = relay
            .search_series("  Breaking   Bad  ", None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);

        let ep_updates = relay.episode_updates(1_700_000_400, 2).await.unwrap();
        assert_eq!(ep_updates.len(), 1);
        assert_eq!(ep_updates[0].record_id, 99901);
        assert_eq!(ep_updates[0].series_id, Some(81189));
        assert_eq!(ep_updates[0].method, "create");

        let received = server.received_requests().await.unwrap();
        let search_req = received.iter().find(|r| r.url.path() == "/search").unwrap();
        assert_eq!(
            search_req.url.query(),
            Some("query=breaking+bad&type=series")
        );
        assert!(
            search_req
                .headers
                .get("accept-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.contains("gzip"))
        );

        let updates_req = received
            .iter()
            .find(|r| r.url.path() == "/updates")
            .unwrap();
        assert_eq!(
            updates_req.url.query(),
            Some("page=0&since=1700000400&type=episodes")
        );
    }

    #[tokio::test]
    async fn partial_episode_translations_backfill_missing_titles_and_default_season_type_and_remote_ids_work()
     {
        use wiremock::matchers::header;

        let server = MockServer::start().await;

        // 1. Partially-translated episodes: ep 1 has English title, ep 2 has null name/overview.
        Mock::given(method("GET"))
            .and(path("/series/500/episodes/default/eng"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [
                        { "id": 5001, "name": "English Ep 1", "overview": "Eng overview 1", "seasonNumber": 1, "number": 1 },
                        { "id": 5002, "name": null, "overview": null, "seasonNumber": 1, "number": 2 }
                    ]
                },
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/500/episodes/default"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "episodes": [
                        { "id": 5001, "name": "Native Ep 1", "overview": "Native overview 1", "seasonNumber": 1, "number": 1 },
                        { "id": 5002, "name": "Native Ep 2", "overview": "Native overview 2", "seasonNumber": 1, "number": 2 }
                    ]
                },
                "links": { "next": null }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. defaultSeasonType (id=3) overrides "official" season filtering, status normalizes
        //    "Upcoming" -> "announced", and nameTranslations[].aliases are captured.
        Mock::given(method("GET"))
            .and(path("/series/500/extended"))
            .and(query_param("meta", "translations"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "id": 500,
                    "name": "Default Type Show",
                    "status": { "name": "Upcoming" },
                    "defaultSeasonType": 3,
                    "translations": {
                        "nameTranslations": [
                            { "language": "eng", "name": "Default Type Show", "isPrimary": true, "aliases": ["Nested Translation Alias"] }
                        ],
                        "overviewTranslations": []
                    },
                    "seasons": [
                        { "id": 10, "number": 1, "name": "Official S1", "type": { "id": 1, "type": "official" } },
                        { "id": 30, "number": 1, "name": "DVD Default S1", "type": { "id": 3, "type": "dvd" } }
                    ],
                    "artworks": [
                        { "type": 1, "image": "https://artworks.thetvdb.com/banners/graphical/banner_fr.jpg", "language": "fra", "score": 10.0 },
                        { "type": 1, "image": "/banners/graphical/banner_en.jpg", "language": "eng", "score": 5.0 },
                        { "type": 23, "image": "https://artworks.thetvdb.com/banners/v4/series/500/clearlogo/logo_low.png", "language": "eng", "score": 2.0 },
                        { "type": 23, "image": "/banners/v4/series/500/clearlogo/logo_hi.png", "language": "eng", "score": 9.5 }
                    ]
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 3. Multiple colliding numeric remoteid candidates are all returned (deduped).
        Mock::given(method("GET"))
            .and(path("/search/remoteid/1396"))
            .and(header("accept", "application/json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "series": { "id": 99999, "name": "Wrong TVMaze Collision", "status": { "name": "Ended" } } },
                    { "series": { "id": 81189, "name": "Breaking Bad", "status": { "name": "Ended" } } }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let eps = relay
            .series_episodes_in_language(500, "default", Some("eng"))
            .await
            .unwrap();
        assert_eq!(eps.len(), 2);
        assert_eq!(eps[0].title.as_deref(), Some("English Ep 1"));
        assert_eq!(eps[0].overview.as_deref(), Some("Eng overview 1"));
        assert_eq!(eps[1].title.as_deref(), Some("Native Ep 2"));
        assert_eq!(eps[1].overview.as_deref(), Some("Native overview 2"));

        let ext = relay.series_extended(500).await.unwrap().unwrap();
        assert_eq!(ext.status.as_deref(), Some("announced"));
        assert_eq!(ext.seasons.len(), 1);
        assert_eq!(ext.seasons[0].name.as_deref(), Some("DVD Default S1"));
        assert!(ext.aliases.iter().any(|a| a == "Nested Translation Alias"));
        assert_eq!(
            ext.banner_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/graphical/banner_en.jpg")
        );
        assert_eq!(
            ext.clearlogo_url.as_deref(),
            Some("https://artworks.thetvdb.com/banners/v4/series/500/clearlogo/logo_hi.png")
        );

        let matches = relay.find_all_series_by_remote_id("1396").await.unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].tvdb_id, 99999);
        assert_eq!(matches[0].status.as_deref(), Some("ended"));
        assert_eq!(matches[1].tvdb_id, 81189);

        // prefer_english_titles=false with en-US yields None for episode translation route.
        let native_prefs = TvdbPreferences {
            language: "en-US".to_string(),
            region: "US".to_string(),
            prefer_english_titles: false,
        };
        assert_eq!(native_prefs.preferred_tvdb_episode_lang(), None);
        let de_prefs = TvdbPreferences {
            language: "de-DE".to_string(),
            region: "DE".to_string(),
            prefer_english_titles: false,
        };
        assert_eq!(de_prefs.preferred_tvdb_episode_lang(), Some("deu"));
    }

    #[tokio::test]
    async fn conditional_etag_revalidation_and_private_relay_bearer_token() {
        use wiremock::matchers::header;

        let server = MockServer::start().await;

        // 1. Private relay test_connection uses GET /languages with static Bearer token (never POST /login).
        Mock::given(method("GET"))
            .and(path("/languages"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": "success",
                "data": [{ "id": "eng", "name": "English" }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        // 2. Series extended 304 when matching If-None-Match is sent, else 200 with weak ETag.
        Mock::given(method("GET"))
            .and(path("/series/81189/extended"))
            .and(query_param("meta", "translations"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .and(header("if-none-match", "W/\"ext-v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/81189/extended"))
            .and(query_param("meta", "translations"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"ext-v1\"")
                    .set_body_json(serde_json::json!({
                        "status": "success",
                        "data": {
                            "id": 81189,
                            "name": "Breaking Bad",
                            "status": { "name": "Ended" }
                        }
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        // 3. Episodes 304 when matching If-None-Match is sent, else 200 with weak ETag.
        Mock::given(method("GET"))
            .and(path("/series/81189/episodes/default"))
            .and(query_param("page", "0"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .and(header("if-none-match", "W/\"eps-v1\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/series/81189/episodes/default"))
            .and(query_param("page", "0"))
            .and(header("authorization", "Bearer priv-relay-secret"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("etag", "W/\"eps-v1\"")
                    .set_body_json(serde_json::json!({
                        "status": "success",
                        "data": {
                            "episodes": [
                                { "id": 1, "name": "Pilot", "seasonNumber": 1, "number": 1 }
                            ]
                        },
                        "links": { "next": null }
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap()
        .with_relay_bearer_token(Some(SecretString::from("priv-relay-secret".to_string())));

        let outcome = relay.test_connection().await.unwrap();
        assert_eq!(outcome.mode, "relay");

        let ext_first = relay
            .series_extended_conditional(81189, None)
            .await
            .unwrap()
            .unwrap();
        let ext_etag = match ext_first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.name, "Breaking Bad");
                etag.expect("ext etag should be returned")
            }
            ConditionalFetch::NotModified => panic!("expected 200 on first ext fetch"),
        };
        assert_eq!(ext_etag, "W/\"ext-v1\"");

        let ext_second = relay
            .series_extended_conditional(81189, Some(&ext_etag))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ext_second, ConditionalFetch::NotModified));

        let eps_first = relay
            .series_episodes_in_language_conditional(81189, "default", None, None)
            .await
            .unwrap();
        let eps_etag = match eps_first {
            ConditionalFetch::Modified { value, etag } => {
                assert_eq!(value.len(), 1);
                etag.expect("single-page eps etag should be returned")
            }
            ConditionalFetch::NotModified => panic!("expected 200 on first eps fetch"),
        };
        assert_eq!(eps_etag, "W/\"eps-v1\"");

        let eps_second = relay
            .series_episodes_in_language_conditional(81189, "default", None, Some(&eps_etag))
            .await
            .unwrap();
        assert!(matches!(eps_second, ConditionalFetch::NotModified));

        // Verify POST /login was never called in private relay mode.
        let received = server.received_requests().await.unwrap();
        assert!(
            received.iter().all(|r| r.url.path() != "/login"),
            "relay mode must never call POST /login"
        );
    }

    #[tokio::test]
    async fn updates_by_type_page_sets_truncated_when_max_pages_has_next() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/updates"))
            .and(query_param("page", "0"))
            .and(query_param("since", "1700000000"))
            .and(query_param("type", "series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{ "recordId": 9999999999_i64, "entityType": "series", "method": "update", "timeStamp": 1700000100 }],
                "links": { "next": "https://relay.example/v4/updates?page=1" }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let page = relay.series_updates_page(1_700_000_000, 1).await.unwrap();
        assert!(page.truncated, "exiting at max_pages with links.next must set truncated=true");
        assert_eq!(page.records.len(), 1);
        assert_eq!(page.records[0].record_id, 9_999_999_999_i64);
    }

    #[tokio::test]
    async fn absolute_episodes_without_season_number_default_to_season_one_and_skip_tba_backfill() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/series/555/episodes/absolute/jpn"))
            .and(query_param("page", "0"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "\"abs-v1\"")
                    .set_body_json(serde_json::json!({
                        "data": {
                            "episodes": [
                                {
                                    "id": 1,
                                    "number": 42,
                                    "absoluteNumber": 42,
                                    "name": "Translated Ep",
                                    "overview": "Localized overview",
                                    "aired": "2020-01-01"
                                },
                                {
                                    "id": 2,
                                    "number": 43,
                                    "absoluteNumber": 43,
                                    "name": null,
                                    "overview": null,
                                    "aired": "2099-01-01"
                                }
                            ]
                        },
                        "links": { "next": null }
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences::default(),
        )
        .unwrap();

        let res = relay
            .series_episodes_in_language_conditional_with_meta(555, "absolute", Some("jpn"), None)
            .await
            .unwrap();
        let ConditionalFetch::Modified { value, etag } = res else {
            panic!("expected Modified");
        };
        assert!(!value.truncated);
        assert_eq!(etag.as_deref(), Some("\"abs-v1\""));
        assert_eq!(value.episodes.len(), 2);
        assert_eq!(value.episodes[0].season_number, 1);
        assert_eq!(value.episodes[0].episode_number, 42);
        assert_eq!(value.episodes[1].season_number, 1);
        assert_eq!(value.episodes[1].episode_number, 43);
        // Note: future TBA row must NOT trigger an unlocalized backfill request (only 1 mock hit).
    }

    #[tokio::test]
    async fn series_extended_falls_back_overview_to_english_when_prefer_english_titles_false() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/series/777/extended"))
            .and(query_param("meta", "translations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": {
                    "id": 777,
                    "name": "Original Title",
                    "translations": {
                        "nameTranslations": [
                            { "language": "fra", "name": "Titre Francais" },
                            { "language": "eng", "name": "English Title" }
                        ],
                        "overviewTranslations": [
                            { "language": "eng", "overview": "English overview fallback" }
                        ]
                    }
                }
            })))
            .expect(1)
            .mount(&server)
            .await;

        let relay = TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            server.uri(),
            TvdbPreferences {
                language: "fr-FR".to_string(),
                region: "FR".to_string(),
                prefer_english_titles: false,
            },
        )
        .unwrap();

        let ext = relay.series_extended(777).await.unwrap().unwrap();
        assert_eq!(ext.name, "Titre Francais");
        assert_eq!(ext.overview.as_deref(), Some("English overview fallback"));
    }
