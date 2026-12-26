use marquee_domain::EpisodeOrdering;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::metadata::{
    AniListNextAiring, AnimeClient, AnimeCourAiring, FribbSyncResult,
    ShowEpisodeKey, TmdbClient, TmdbPreferences, TvMazeClient, TvdbClient, TvdbPreferences,
    collect_unique_aliases, correlate_anime_episodes, normalize_episode_ordering,
};
use secrecy::SecretString;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn tmdb_v3_and_v4_auth_details_find_episode_groups_and_429_retry() {
    let server = MockServer::start().await;

    // Constructor blocks cloud metadata SSRF targets
    assert!(
        TmdbClient::new(
            HttpClientFactory::new_default(),
            "http://169.254.169.254/3",
            SecretString::from("v3key"),
            TmdbPreferences::default(),
        )
        .is_err()
    );

    // v3 api_key test_connection + movie search with 429 Retry-After backoff
    Mock::given(method("GET"))
        .and(path("/configuration"))
        .and(query_param("api_key", "v3key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .and(query_param("api_key", "v3key"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .and(query_param("api_key", "v3key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "id": 603,
                "title": "The Matrix",
                "release_date": "1999-03-31",
                "overview": "A computer hacker learns about the true nature of reality.",
                "poster_path": "",
                "backdrop_path": "/matrix_bd.jpg",
                "vote_average": 0.0
            }]
        })))
        .mount(&server)
        .await;

    // Movie details with empty external_ids.imdb_id falling back cleanly to root imdb_id
    Mock::given(method("GET"))
        .and(path("/movie/603"))
        .and(query_param("api_key", "v3key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 603,
            "title": "The Matrix",
            "release_date": "1999-03-31",
            "overview": null,
            "status": "Released",
            "original_language": "EN",
            "poster_path": "/matrix.jpg",
            "backdrop_path": "",
            "runtime": 136,
            "imdb_id": "tt0133093",
            "genres": null,
            "external_ids": { "imdb_id": "  " },
            "release_dates": {
                "results": [{
                    "iso_3166_1": "DE",
                    "release_dates": [{ "certification": "16", "release_date": "1999-06-17T00:00:00Z", "type": 3 }]
                }, {
                    "iso_3166_1": "US",
                    "release_dates": [{ "certification": "R", "release_date": "1999-09-21T00:00:00Z", "type": 5 }]
                }]
            }
        })))
        .mount(&server)
        .await;

    // Find TV by TVDB ID checking image constants and zero vote_average filtering
    Mock::given(method("GET"))
        .and(path("/find/81189"))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tv_results": [{
                "id": 1396,
                "name": "Breaking Bad",
                "first_air_date": "2008-01-20",
                "poster_path": "/bb.jpg",
                "backdrop_path": null,
                "vote_average": 0.0
            }]
        })))
        .mount(&server)
        .await;

    // TV episode group details sorting buckets & episodes cleanly
    Mock::given(method("GET"))
        .and(path("/tv/episode_group/grp_abs_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "grp_abs_1",
            "name": "Absolute",
            "type": 2,
            "groups": [{
                "order": 1,
                "name": "Season 1",
                "episodes": [
                    { "order": 1, "episode_number": 2, "name": "Ep 2", "runtime": 24 },
                    { "order": 0, "episode_number": 1, "name": "Ep 1", "runtime": 0 }
                ]
            }]
        })))
        .mount(&server)
        .await;

    let tmdb_v3 = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("v3key"),
        TmdbPreferences::default(),
    )
    .unwrap();

    let outcome = tmdb_v3.test_connection().await.unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.token_type, "v3_api_key");

    let results = tmdb_v3.search_movie("The Matrix", None).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].tmdb_id, 603);
    assert!(results[0].poster_url.is_none());

    let movie = tmdb_v3.movie_details(603).await.unwrap();
    assert_eq!(movie.imdb_id.as_deref(), Some("tt0133093"));
    assert_eq!(movie.content_rating.as_deref(), Some("R"));
    assert_eq!(movie.in_cinemas_date.as_deref(), Some("1999-06-17"));
    assert_eq!(movie.physical_release_date.as_deref(), Some("1999-09-21"));
    assert!(movie.backdrop_url.is_none());

    let found = tmdb_v3.find_tv_by_tvdb_id(81189).await.unwrap().unwrap();
    assert_eq!(found.tmdb_id, 1396);
    assert!(found.poster_url.as_deref().unwrap().starts_with("https://image.tmdb.org/t/p/w500"));
    assert!(found.vote_average.is_none());

    let grp = tmdb_v3.tv_episode_group_details("grp_abs_1").await.unwrap();
    assert_eq!(grp.group_type_label, "Absolute");
    assert_eq!(grp.groups[0].episodes[0].title.as_deref(), Some("Ep 1"));
    assert_eq!(grp.groups[0].episodes[0].runtime_mins, None);

    // v4 Bearer JWT (>60 chars containing '.') sends Authorization: Bearer
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ2NCJ9.signature_padding_to_exceed_sixty_characters_cleanly";
    Mock::given(method("GET"))
        .and(path("/configuration"))
        .and(header("authorization", format!("Bearer {jwt}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&server)
        .await;

    let tmdb_v4 = TmdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from(jwt),
        TmdbPreferences::default(),
    )
    .unwrap();
    let v4_out = tmdb_v4.test_connection().await.unwrap();
    assert_eq!(v4_out.token_type, "v4_bearer");
}

#[tokio::test]
async fn tvdb_jwt_caching_401_refresh_and_episodes_pagination() {
    let server = MockServer::start().await;

    // First login returns token_v1
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "token": "jwt_v1" }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // Second login after 401 invalidation returns jwt_v2
    Mock::given(method("POST"))
        .and(path("/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "token": "jwt_v2" }
        })))
        .mount(&server)
        .await;

    // Extended endpoint rejects jwt_v1 with 401, succeeds on jwt_v2
    Mock::given(method("GET"))
        .and(path("/series/81189/extended"))
        .and(header("authorization", "Bearer jwt_v1"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/series/81189/extended"))
        .and(header("authorization", "Bearer jwt_v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "id": 81189,
                "name": "Breaking Bad",
                "firstAired": "2008-01-20",
                "status": { "name": "Ended" },
                "year": "2008",
                "remoteIds": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ],
                "aliases": [{ "name": "Breaking Bad" }, { "name": "breaking bad" }],
                "seasons": [{ "number": 1 }, { "number": 2 }]
            }
        })))
        .mount(&server)
        .await;

    // Paginated episodes endpoint reusing cached jwt_v2
    Mock::given(method("GET"))
        .and(path("/series/81189/episodes/default"))
        .and(query_param("page", "0"))
        .and(header("authorization", "Bearer jwt_v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "episodes": [{
                    "id": 1001,
                    "name": "Pilot",
                    "aired": "2008-01-20",
                    "runtime": 58,
                    "seasonNumber": 1,
                    "number": 1,
                    "absoluteNumber": 1
                }]
            },
            "links": { "next": null }
        })))
        .mount(&server)
        .await;

    let tvdb = TvdbClient::new(
        HttpClientFactory::new_default(),
        server.uri(),
        SecretString::from("project_api_key"),
        Some(SecretString::from("123456")),
    )
    .unwrap();

    let ext = tvdb.series_extended(81189).await.unwrap().unwrap();
    assert_eq!(ext.name, "Breaking Bad");
    assert_eq!(ext.imdb_id.as_deref(), Some("tt0903747"));
    assert_eq!(ext.tmdb_id, Some(1396));
    assert_eq!(ext.aliases, vec!["Breaking Bad"]);

    let eps = tvdb.series_episodes(81189, "default").await.unwrap();
    assert_eq!(eps.len(), 1);
    assert_eq!(eps[0].title.as_deref(), Some("Pilot"));
    assert_eq!(eps[0].runtime_mins, Some(58));

    let test = tvdb.test_connection().await.unwrap();
    assert_eq!(test.mode, "user_pin");
}

#[tokio::test]
async fn tvmaze_safe_redirects_blocks_ssrf_and_guards_empty_sort_title() {
    let server = MockServer::start().await;

    // Unsafe redirect target -> SSRF blocked
    Mock::given(method("GET"))
        .and(path("/lookup/shows"))
        .and(query_param("imdb", "tt9999999"))
        .respond_with(
            ResponseTemplate::new(301)
                .insert_header("Location", "http://169.254.169.254/latest/meta-data/"),
        )
        .mount(&server)
        .await;

    // Safe relative redirect -> succeeds + loads episodes
    Mock::given(method("GET"))
        .and(path("/lookup/shows"))
        .and(query_param("imdb", "tt0903747"))
        .respond_with(ResponseTemplate::new(301).insert_header("Location", "/shows/169"))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/shows/169"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 169,
            "name": "Breaking Bad",
            "network": { "name": "AMC" }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/shows/169/episodes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "season": 1,
                "number": 1,
                "airstamp": "2008-01-21T02:00:00+00:00",
                "runtime": 58
            },
            {
                "season": 1,
                "number": 2,
                "airstamp": null,
                "runtime": 0
            }
        ])))
        .mount(&server)
        .await;

    // Singlesearch returning empty title must NOT match (fixes v1 `actual.is_empty()` bypass)
    Mock::given(method("GET"))
        .and(path("/singlesearch/shows"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 777,
            "name": "   ",
            "webChannel": { "name": "Netflix" }
        })))
        .mount(&server)
        .await;

    let tvmaze = TvMazeClient::new(HttpClientFactory::new_default(), server.uri()).unwrap();

    let ssrf_err = tvmaze
        .fetch_show_and_episodes(Some("tt9999999"), None, "Evil")
        .await
        .unwrap_err();
    let err_lower = format!("{ssrf_err:#}").to_ascii_lowercase();
    assert!(
        err_lower.contains("metadata") || err_lower.contains("blocked"),
        "unexpected SSRF error chain: {ssrf_err:#}"
    );

    let (meta, eps) = tvmaze
        .fetch_show_and_episodes(Some("tt0903747"), None, "Breaking Bad")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta.broadcast_type.as_deref(), Some("broadcast"));
    assert_eq!(meta.network_name.as_deref(), Some("AMC"));
    assert_eq!(eps.len(), 2);
    assert_eq!(eps[0].runtime_mins, Some(58));
    assert_eq!(eps[1].runtime_mins, None);

    let fallback = tvmaze
        .fetch_show_and_episodes(None, None, "Valid Show Title")
        .await
        .unwrap();
    assert!(fallback.is_none());
}

#[tokio::test]
async fn anime_anilist_fribb_thexem_and_multi_cour_correlation() {
    let server = MockServer::start().await;

    // AniList: 404 returns None cleanly, null synonyms succeed cleanly
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "Media": {
                    "id": 154587,
                    "idMal": 52991,
                    "format": "TV",
                    "status": "FINISHED",
                    "episodes": 28,
                    "title": { "romaji": "Sousou no Frieren", "english": "Frieren: Beyond Journey's End", "native": "葬送のフリーレン" },
                    "synonyms": null,
                    "nextAiringEpisode": { "episode": 3, "airingAt": 1735689600 },
                    "relations": { "edges": [] }
                }
            }
        })))
        .mount(&server)
        .await;

    // Fribb: mix of polymorphic themoviedb_id forms + 1 malformed element + ETag 304
    Mock::given(method("GET"))
        .and(path("/fribb.json"))
        .and(header("if-none-match", "\"etag-1\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/fribb.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"etag-1\"")
                .set_body_json(serde_json::json!([
                    {
                        "anilist_id": 154587,
                        "anidb_id": 17617,
                        "mal_id": 52991,
                        "themoviedb_id": { "tv": 209867 },
                        "thetvdb_id": 424536,
                        "imdb_id": "tt22248376",
                        "type": "TV",
                        "season": { "tmdb": 2, "tvdb": 2 }
                    },
                    {
                        "anilist_id": "malformed_string_should_skip_row"
                    }
                ])),
        )
        .mount(&server)
        .await;

    // TheXEM: first failure ("data": "failure") does not crash serde; valid response populates tvdb+scene+anidb
    Mock::given(method("GET"))
        .and(path("/xem/map/all"))
        .and(query_param("id", "999"))
        .and(query_param("origin", "tvdb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "failure",
            "data": "no show with that id found",
            "message": "failure"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/xem/map/all"))
        .and(query_param("id", "424536"))
        .and(query_param("origin", "tvdb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "data": [{
                "tvdb": { "season": 2, "episode": 3, "absolute": 31 },
                "scene": { "season": 2, "episode": 3, "absolute": 31 },
                "anidb": { "season": 1, "episode": 3, "absolute": 31 }
            }]
        })))
        .mount(&server)
        .await;

    let anime = AnimeClient::new(
        HttpClientFactory::new_default(),
        format!("{}/graphql", server.uri()),
        format!("{}/fribb.json", server.uri()),
        format!("{}/xem", server.uri()),
    )
    .unwrap();

    assert_eq!(
        normalize_episode_ordering("TVDB"),
        EpisodeOrdering::TvdbAired
    );

    let al = anime.fetch_anilist_by_id(154587).await.unwrap().unwrap();
    assert_eq!(al.mal_id, Some(52991));
    let aliases = collect_unique_aliases(&al, &["Frieren".to_string()]);
    assert!(aliases.contains(&"Sousou no Frieren".to_string()));

    let sync = anime.sync_fribb_index(None).await.unwrap();
    let FribbSyncResult::Updated {
        etag,
        skipped_malformed,
        indexed,
        index,
        ..
    } = sync
    else {
        panic!("expected FribbSyncResult::Updated");
    };
    assert_eq!(etag.as_deref(), Some("\"etag-1\""));
    assert_eq!(skipped_malformed, 1);
    assert_eq!(indexed, 1);
    let entry = index.lookup_by_anilist(154587).unwrap();
    assert_eq!(entry.tmdb_id, Some(209867));
    assert_eq!(entry.season_tmdb, Some(2));

    let cached_hit = anime.sync_fribb_index(etag.as_deref()).await.unwrap();
    assert!(matches!(cached_hit, FribbSyncResult::SkippedNotModified));

    assert!(anime.fetch_xem_by_tvdb(999).await.unwrap().is_empty());
    let xem = anime.fetch_xem_by_tvdb(424536).await.unwrap();
    assert_eq!(xem.len(), 1);
    assert_eq!(xem[0].anidb_episode, Some(3));

    // Multi-cour correlation: AniList nextAiringEpisode = 3 maps to Season 2 Ep 3 (NOT Season 1 Ep 3!)
    let correlated = correlate_anime_episodes(
        &[
            ShowEpisodeKey {
                season_number: 1,
                episode_number: 3,
                existing_absolute: None,
                has_air_timestamp: false,
            },
            ShowEpisodeKey {
                season_number: 2,
                episode_number: 3,
                existing_absolute: None,
                has_air_timestamp: false,
            },
        ],
        &xem,
        &[AnimeCourAiring {
            anilist_id: 154587,
            season_tmdb: entry.season_tmdb,
            season_tvdb: entry.season_tvdb,
            next_airing: Some(AniListNextAiring {
                episode: 3,
                airing_at: 1735689600,
            }),
        }],
    );
    assert!(correlated[0].air_timestamp.is_none());
    assert!(correlated[1].air_timestamp.is_some());
    assert_eq!(correlated[1].absolute_number, Some(31));
}

#[tokio::test]
async fn anime_xem_fribb_correlation_and_redirect_guards() {
    let server = MockServer::start().await;

    // 1. TheXEM origin=anidb without row.tvdb preserves AniDB coordinates
    Mock::given(method("GET"))
        .and(path("/xem/map/all"))
        .and(query_param("id", "7777"))
        .and(query_param("origin", "anidb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "result": "success",
            "data": [{
                "anidb": { "season": 1, "episode": 4, "absolute": 4 },
                "scene": { "season": 0, "episode": 4, "absolute": 4 }
            }]
        })))
        .mount(&server)
        .await;

    // 2. Fribb stringified fields, zero ID rejection, split-cour lookup_by_anidb
    Mock::given(method("GET"))
        .and(path("/fribb2.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "anilist_id": 1001,
                "anidb_id": 5000,
                "thetvdb_id": "99887",
                "themoviedb_id": { "tv": 111 },
                "season": { "tmdb": "1", "tvdb": 1 }
            },
            {
                "anilist_id": 1002,
                "anidb_id": 5000,
                "themoviedb_id": "222",
                "season": { "tmdb": "2", "tvdb": "2" }
            },
            {
                "anilist_id": 0,
                "anidb_id": 0
            }
        ])))
        .mount(&server)
        .await;

    let anime = AnimeClient::new(
        HttpClientFactory::new_default(),
        format!("{}/graphql", server.uri()),
        format!("{}/fribb2.json", server.uri()),
        format!("{}/xem", server.uri()),
    )
    .unwrap();

    let xem_adb = anime.fetch_xem_by_anidb(7777).await.unwrap();
    assert_eq!(xem_adb.len(), 1);
    assert_eq!(xem_adb[0].tvdb_season, None);
    assert_eq!(xem_adb[0].anidb_episode, Some(4));
    assert_eq!(xem_adb[0].scene_episode, Some(4));

    let FribbSyncResult::Updated { indexed, index, .. } = anime.sync_fribb_index(None).await.unwrap() else {
        panic!("expected FribbSyncResult::Updated");
    };
    assert_eq!(indexed, 2);
    assert_eq!(index.lookup_by_anidb(5000).len(), 2);
    assert_eq!(index.lookup_by_anilist(1001).unwrap().tvdb_id, Some(99887));
    assert!(index.lookup_by_anilist(0).is_none());

    // 3. correlate_anime_episodes: ignore existing_absolute = Some(0), don't match special or double-stamp
    let corr = correlate_anime_episodes(
        &[
            ShowEpisodeKey {
                season_number: 0,
                episode_number: 1,
                existing_absolute: Some(1),
                has_air_timestamp: false,
            },
            ShowEpisodeKey {
                season_number: 1,
                episode_number: 1,
                existing_absolute: Some(0),
                has_air_timestamp: false,
            },
            ShowEpisodeKey {
                season_number: 2,
                episode_number: 1,
                existing_absolute: Some(1),
                has_air_timestamp: false,
            },
        ],
        &[],
        &[AnimeCourAiring {
            anilist_id: 999,
            season_tmdb: None,
            season_tvdb: None,
            next_airing: Some(AniListNextAiring {
                episode: 1,
                airing_at: 1735689600,
            }),
        }],
    );
    assert!(corr[0].air_timestamp.is_none());
    assert_eq!(corr[1].absolute_number, Some(1));
    assert!(corr[1].air_timestamp.is_some());
    assert!(corr[2].air_timestamp.is_none());

    // 2. AnimeClient: redacts URL creds in Debug, blocks redirects on AniList/XEM, fails closed on
    // empty GraphQL search error payload, preserves Fribb season 0, and tolerates N/A/false sentinels
    Mock::given(method("POST"))
        .and(path("/anilist-redir"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", format!("{}/other", server.uri())))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/xem-redir/map/all"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", format!("{}/other", server.uri())))
        .mount(&server)
        .await;

    let anime_redir = AnimeClient::new(
        HttpClientFactory::new_default(),
        format!("{}/anilist-redir", server.uri()),
        format!("{}/fribb-ok.json", server.uri()),
        format!("{}/xem-redir", server.uri()),
    )
    .unwrap();
    assert!(anime_redir.fetch_anilist_by_id(1).await.is_err());
    assert!(anime_redir.fetch_xem_by_tvdb(1).await.is_err());

    Mock::given(method("POST"))
        .and(path("/anilist-err"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "errors": [{ "status": 500, "message": "upstream failure" }],
            "data": { "Page": { "media": [] } }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fribb-sentinels.json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "anilist_id": 2001,
                "anidb_id": 6001,
                "mal_id": "N/A",
                "thetvdb_id": false,
                "season": { "tmdb": 0, "tvdb": 0 }
            }
        ])))
        .mount(&server)
        .await;

    let cred_err = AnimeClient::new(
        HttpClientFactory::new_default(),
        "https://user:secret-pass@anilist.invalid/graphql",
        format!("{}/fribb-sentinels.json", server.uri()),
        format!("{}/xem-redir", server.uri()),
    )
    .unwrap_err();
    assert!(!cred_err.to_string().contains("secret-pass"));

    let anime_err = AnimeClient::new(
        HttpClientFactory::new_default(),
        format!("{}/anilist-err", server.uri()),
        format!("{}/fribb-sentinels.json", server.uri()),
        format!("{}/xem-redir", server.uri()),
    )
    .unwrap();
    assert!(anime_err.search_anilist_by_title("Frieren").await.is_err());

    let FribbSyncResult::Updated {
        skipped_malformed,
        indexed,
        index,
        ..
    } = anime_err.sync_fribb_index(None).await.unwrap()
    else {
        panic!("expected FribbSyncResult::Updated");
    };
    assert_eq!(skipped_malformed, 0);
    assert_eq!(indexed, 1);
    let entry = index.lookup_by_anilist(2001).unwrap();
    assert_eq!(entry.season_tmdb, Some(0));
    assert_eq!(entry.season_tvdb, Some(0));
}

#[tokio::test]
async fn tvdb_single_flight_refresh_and_tvmaze_matching_and_redirect_guards() {
    use futures::future::join_all;
    use std::time::Duration;
    use marquee_integrations::resilience::HttpResilience;

    let server = MockServer::start().await;

    // 4. TvdbClient: single-flight 401 refresh without cascading invalidation, absoluteNumber=0 filtered, dup page stop
    Mock::given(method("POST"))
        .and(path("/tvdb/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "token": "old_jwt" }
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/tvdb/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "token": "fresh_jwt" }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tvdb/series/555/episodes/default"))
        .and(header("authorization", "Bearer old_jwt"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tvdb/series/555/episodes/default"))
        .and(header("authorization", "Bearer fresh_jwt"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "episodes": [
                    { "id": 10, "seasonNumber": 1, "number": 1, "absoluteNumber": 0 }
                ]
            },
            "links": { "next": "page=1" }
        })))
        .mount(&server)
        .await;

    let tvdb = TvdbClient::new(
        HttpClientFactory::new_default(),
        format!("{}/tvdb", server.uri()),
        SecretString::from("tvdb-key"),
        None,
    )
    .unwrap()
    .with_resilience(HttpResilience::with_retry_delays(
        Duration::from_millis(5),
        Duration::from_millis(20),
        1,
    ));
    let _ = tvdb.series_episodes(555, "default").await;
    let both = join_all([
        tvdb.series_episodes(555, "default"),
        tvdb.series_episodes(555, "default"),
    ])
    .await;
    assert_eq!(both[0].as_ref().unwrap()[0].absolute_number, None);
    assert_eq!(both[1].as_ref().unwrap().len(), 1);

    // 5. TvMazeClient: short title "You" must NOT match "Young Sheldon", and 400 IMDb lookup falls through
    Mock::given(method("GET"))
        .and(path("/tvmaze/lookup/shows"))
        .and(query_param("imdb", "bad-id"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tvmaze/singlesearch/shows"))
        .and(query_param("q", "You"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 9001,
            "name": "Young Sheldon"
        })))
        .mount(&server)
        .await;
    let tvmaze = TvMazeClient::new(HttpClientFactory::new_default(), format!("{}/tvmaze", server.uri())).unwrap();
    let ym = tvmaze.fetch_show_and_episodes(Some("bad-id"), None, "You").await.unwrap();
    assert!(ym.is_none());

    // 1. TvMazeClient blocks cross-origin redirects
    Mock::given(method("GET"))
        .and(path("/tvmaze/lookup/shows"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "http://evil.example/shows/1"))
        .mount(&server)
        .await;
    let tvmaze = TvMazeClient::new(
        HttpClientFactory::new_default(),
        format!("{}/tvmaze", server.uri()),
    )
    .unwrap();
    assert!(
        tvmaze
            .fetch_show_and_episodes(Some("tt0133093"), None, "Matrix")
            .await
            .is_err()
    );

}

#[tokio::test]
async fn tmdb_bearer_prefix_null_fields_and_input_validation() {
    let server = MockServer::start().await;

    // 6. TmdbClient: strips "Bearer " prefix, accepts explicit JSON nulls on nested structs, rejects invalid date
    let raw_jwt = "eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiJ2NCJ9.signature_padding_to_exceed_sixty_characters_cleanly";
    Mock::given(method("GET"))
        .and(path("/tmdb/configuration"))
        .and(header("authorization", format!("Bearer {raw_jwt}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tmdb/movie/603"))
        .and(header("authorization", format!("Bearer {raw_jwt}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 603,
            "title": "The Matrix",
            "release_date": "1999-03-31",
            "genres": null,
            "external_ids": null,
            "release_dates": {
                "results": [{
                    "iso_3166_1": "US",
                    "release_dates": [
                        { "release_date": "0000-00-00T00:00:00Z", "type": 3 },
                        { "release_date": "1999-03-31T00:00:00Z", "type": 3 }
                    ]
                }]
            }
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        format!("{}/tmdb", server.uri()),
        SecretString::from(format!("Bearer {raw_jwt}")),
        TmdbPreferences::default(),
    )
    .unwrap();
    assert_eq!(tmdb.test_connection().await.unwrap().token_type, "v4_bearer");
    let details = tmdb.movie_details(603).await.unwrap();
    assert_eq!(details.in_cinemas_date.as_deref(), Some("1999-03-31"));
}

#[tokio::test]
async fn tmdb_search_movie_uses_primary_release_year_and_parses_original_title() {
    let server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/tmdb/search/movie"))
        .and(query_param("query", "gold"))
        .and(query_param("primary_release_year", "2022"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "id": 760926,
                "title": "Gold",
                "original_title": "Gold",
                "release_date": "2022-01-13"
            }]
        })))
        .mount(&server)
        .await;

    let tmdb = TmdbClient::new(
        HttpClientFactory::new_default(),
        format!("{}/tmdb", server.uri()),
        SecretString::from("v3key".to_string()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let hits = tmdb.search_movie("Gold", Some(2022)).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].tmdb_id, 760926);
    assert_eq!(hits[0].year, Some(2022));
    assert_eq!(hits[0].original_title.as_deref(), Some("Gold"));
}

#[tokio::test]
async fn tmdb_keyless_relay_omits_credentials_validates_json_and_blocks_official_host() {
    let server = MockServer::start().await;

    // Must refuse the official TMDB API origin in keyless relay mode.
    assert!(
        TmdbClient::new_relay(
            HttpClientFactory::new_default(),
            "https://api.themoviedb.org/3",
            TmdbPreferences::default(),
        )
        .is_err()
    );

    // Reject HTML/non-JSON 200 responses from misconfigured reverse proxies.
    Mock::given(method("GET"))
        .and(path("/bad-proxy/configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>not json</html>"))
        .mount(&server)
        .await;

    let bad_relay = TmdbClient::new_relay(
        HttpClientFactory::new_default(),
        format!("{}/bad-proxy", server.uri()),
        TmdbPreferences::default(),
    )
    .unwrap();
    assert!(bad_relay.is_relay());
    assert!(bad_relay.test_connection().await.is_err());

    // Valid keyless relay: succeeds with zero Authorization header and zero api_key param.
    Mock::given(method("GET"))
        .and(path("/3/configuration"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "images": { "base_url": "http://image.tmdb.org/t/p/" }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/3/search/movie"))
        .and(query_param("query", "dune"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "id": 438631,
                "title": "Dune",
                "release_date": "2021-09-15"
            }]
        })))
        .mount(&server)
        .await;

    let relay = TmdbClient::new_relay(
        HttpClientFactory::new_default(),
        format!("{}/3", server.uri()),
        TmdbPreferences::default(),
    )
    .unwrap();

    let test = relay.test_connection().await.unwrap();
    assert_eq!(test.token_type, "relay");

    let hits = relay.search_movie("Dune", None).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].tmdb_id, 438631);

    let received = server.received_requests().await.unwrap();
    for req in received
        .iter()
        .filter(|r| r.url.path().starts_with("/3/"))
    {
        assert!(
            req.headers.get("authorization").is_none(),
            "keyless TMDB relay must not send Authorization header"
        );
        assert!(
            !req.url.query_pairs().any(|(k, _)| k == "api_key"),
            "keyless TMDB relay must not send api_key query param"
        );
    }
}

#[tokio::test]
async fn tvdb_keyless_relay_supports_search_extended_remote_updates_and_absolute_episodes() {
    let server = MockServer::start().await;

    // Must refuse the official TVDB API origin in keyless relay mode.
    assert!(
        TvdbClient::new_relay(
            HttpClientFactory::new_default(),
            "https://api4.thetvdb.com/v4",
            TvdbPreferences::default(),
        )
        .is_err()
    );

    Mock::given(method("GET"))
        .and(path("/v4/languages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": [{ "id": "eng", "name": "English" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/search"))
        .and(query_param("query", "breaking bad"))
        .and(query_param("type", "series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": [{
                "tvdb_id": "81189",
                "name": "Breaking Bad",
                "year": "2008",
                "overview": "A chemistry teacher diagnosed with cancer.",
                "image_url": "/banners/posters/81189.jpg",
                "remote_ids": [
                    { "id": "tt0903747", "sourceName": "IMDB" },
                    { "id": "1396", "sourceName": "TheMovieDB.com" }
                ]
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/search/remoteid/tt0903747"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": [{
                "series": {
                    "id": 81189,
                    "name": "Breaking Bad",
                    "year": "2008",
                    "image": "https://artworks.thetvdb.com/banners/posters/81189.jpg"
                }
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/extended"))
        .and(query_param("meta", "translations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": {
                "id": 81189,
                "name": "Breaking Bad",
                "firstAired": "2008-01-20",
                "year": "2008",
                "averageRuntime": 47,
                "status": { "name": "Ended" },
                "originalNetwork": { "name": "AMC" },
                "genres": [{ "name": "Drama" }, { "name": "Crime" }],
                "contentRatings": [{ "name": "TV-MA", "country": "usa" }],
                "artworks": [
                    { "type": 2, "image": "/banners/posters/81189-en.jpg", "language": "eng", "score": 9000 },
                    { "type": 3, "image": "/banners/fanart/81189-bg.jpg", "language": null, "score": 8000 }
                ],
                "remoteIds": [
                    { "id": "tt0903747", "type": 2 },
                    { "id": "1396", "type": 12 }
                ],
                "seasons": [
                    { "number": 1, "name": "Season 1", "type": { "type": "official" }, "image": "/banners/s1.jpg" }
                ],
                "translations": {
                    "nameTranslations": [{ "language": "eng", "name": "Breaking Bad" }],
                    "overviewTranslations": [{ "language": "eng", "overview": "Localized overview." }]
                }
            }
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/v4/series/81189/episodes/absolute"))
        .and(query_param("page", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": {
                "episodes": [{
                    "id": 1001,
                    "name": "Pilot",
                    "aired": "2008-01-20",
                    "runtime": 58,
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
        .and(path("/v4/updates"))
        .and(query_param("since", "1700000000"))
        .and(query_param("type", "series"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "success",
            "data": [
                { "entityType": "series", "method": "update", "recordId": 81189, "timeStamp": 1700000500 }
            ],
            "links": { "next": null }
        })))
        .mount(&server)
        .await;

    let tvdb = TvdbClient::new_relay(
        HttpClientFactory::new_default(),
        format!("{}/v4", server.uri()),
        TvdbPreferences::default(),
    )
    .unwrap();
    assert!(tvdb.is_relay());

    let outcome = tvdb.test_connection().await.unwrap();
    assert_eq!(outcome.mode, "relay");

    let search_hits = tvdb.search_series("Breaking Bad", Some(2008)).await.unwrap();
    assert_eq!(search_hits.len(), 1);
    assert_eq!(search_hits[0].tvdb_id, 81189);
    assert_eq!(search_hits[0].tmdb_id, Some(1396));
    assert_eq!(search_hits[0].imdb_id.as_deref(), Some("tt0903747"));
    assert_eq!(
        search_hits[0].poster_url.as_deref(),
        Some("https://artworks.thetvdb.com/banners/posters/81189.jpg")
    );

    let remote_hit = tvdb
        .find_series_by_remote_id("tt0903747")
        .await
        .unwrap()
        .expect("remote match");
    assert_eq!(remote_hit.tvdb_id, 81189);

    let ext = tvdb.series_extended(81189).await.unwrap().unwrap();
    assert_eq!(ext.overview.as_deref(), Some("Localized overview."));
    assert_eq!(ext.network_name.as_deref(), Some("AMC"));
    assert_eq!(ext.content_rating.as_deref(), Some("TV-MA"));
    assert_eq!(ext.runtime_mins, Some(47));
    assert_eq!(ext.genres, vec!["Drama", "Crime"]);
    assert_eq!(
        ext.poster_url.as_deref(),
        Some("https://artworks.thetvdb.com/banners/posters/81189-en.jpg")
    );
    assert_eq!(
        ext.backdrop_url.as_deref(),
        Some("https://artworks.thetvdb.com/banners/fanart/81189-bg.jpg")
    );
    assert_eq!(ext.seasons.len(), 1);
    assert_eq!(ext.seasons[0].season_number, 1);

    let abs_eps = tvdb.series_episodes(81189, "absolute").await.unwrap();
    assert_eq!(abs_eps.len(), 1);
    assert_eq!(abs_eps[0].absolute_number, Some(1));

    let updates = tvdb.series_updates(1_700_000_000, 5).await.unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].record_id, 81189);

    // Keyless relay must never POST /login or attach Authorization headers.
    let received = server.received_requests().await.unwrap();
    for req in &received {
        assert_ne!(req.url.path(), "/v4/login", "relay must never call /login");
        assert!(
            req.headers.get("authorization").is_none(),
            "keyless TVDB relay must not send Authorization header"
        );
    }
}

#[tokio::test]
#[ignore = "Requires live TVDB_API_KEY (and optional TVDB_PIN) environment variable"]
async fn live_tvdb_direct_smoke() {
    let api_key = std::env::var("TVDB_API_KEY").expect("TVDB_API_KEY env var required");
    let pin = std::env::var("TVDB_PIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(SecretString::from);
    let tvdb = TvdbClient::new(
        HttpClientFactory::new_default(),
        marquee_integrations::metadata::DEFAULT_TVDB_BASE_URL,
        SecretString::from(api_key),
        pin,
    )
    .expect("build TvdbClient");

    let test = tvdb.test_connection().await.expect("TVDB test_connection");
    assert!(test.latency_ms < 15_000);

    let ext = tvdb
        .series_extended(81189)
        .await
        .expect("series_extended")
        .expect("Breaking Bad found");
    assert_eq!(ext.tvdb_id, 81189);
    assert_eq!(ext.imdb_id.as_deref(), Some("tt0903747"));
    assert_eq!(ext.tmdb_id, Some(1396));
    assert!(!ext.seasons.is_empty());

    let eps = tvdb
        .series_episodes(81189, "default")
        .await
        .expect("series_episodes");
    assert!(eps.len() >= 60);
}
