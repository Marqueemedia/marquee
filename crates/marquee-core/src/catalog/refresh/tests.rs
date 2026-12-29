//! Unit tests for catalog metadata refresh, ETag conditional revalidation, and rematching.
//!
//! Exercises `CatalogService` refresh orchestration against mock TMDB/TVDB endpoints.
//! Does *not* own remote adapter parsing tests (`marquee-integrations`).
//! Invariant: verifies non-destructive ID linking, merge hooks, and rollback safety.

use std::sync::Arc;

use marquee_domain::{EpisodeOrdering, SeriesType};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::metadata::FribbEntry;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::catalog::{UpsertAliasInput, UpsertEpisodeInput, UpsertSeasonInput, UpsertSeriesInput};
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::events::EventBus;
use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};

#[tokio::test]
async fn refresh_supports_episode_group_tvdb_aired_tvdb_resolution_and_rematch_cleanup() {
    let server = MockServer::start().await;

    // 1. TVDB-only show resolves TMDB ID via /find/424536
    Mock::given(method("GET"))
        .and(path("/tmdb/find/424536"))
        .and(query_param("external_source", "tvdb_id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "movie_results": [],
            "tv_results": [{
                "id": 209867,
                "name": "Frieren",
                "first_air_date": "2023-09-29"
            }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/tmdb/tv/209867"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 209867,
            "name": "Frieren: Beyond Journey's End",
            "original_name": "葬送のフリーレン",
            "first_air_date": "2023-09-29",
            "status": "Returning Series",
            "original_language": "ja",
            "external_ids": { "tvdb_id": 424536, "imdb_id": "tt22248376" },
            "seasons": [{ "season_number": 1, "name": "Season 1" }]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/tmdb/tv/episode_group/grp-arcs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "grp-arcs",
            "name": "Story Arcs",
            "type": 5,
            "groups": [{
                "order": 1,
                "name": "Arc 1",
                "episodes": [{
                    "order": 0,
                    "episode_number": 1,
                    "name": "Arc Ep 1",
                    "air_date": "2023-09-29"
                }]
            }]
        })))
        .mount(&server)
        .await;

    // TVDB mock for TvdbAired + prefer_english_titles ("eng")
    Mock::given(method("POST"))
        .and(path("/tvdb/login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": { "token": "tvdb-jwt" }
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tvdb/series/424536/episodes/default/eng"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "episodes": [{
                    "id": 9001,
                    "name": "TVDB English Title",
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

    // Rematch target TMDB 300001
    Mock::given(method("GET"))
        .and(path("/tmdb/tv/300001"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": 300001,
            "name": "New Show",
            "original_name": "Original New Show",
            "first_air_date": "2024-01-01",
            "status": "Ended",
            "original_language": "en",
            "seasons": [{ "season_number": 1, "name": "Season 1" }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/tmdb/tv/300001/season/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "episodes": [{
                "season_number": 1,
                "episode_number": 1,
                "name": "Pilot",
                "air_date": "2024-01-01"
            }]
        })))
        .mount(&server)
        .await;

    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db.clone(), EventBus::new());
    let config = ConfigStore::new(db.clone(), Arc::new(SecretKey::ephemeral_for_tests()));
    let settings = SettingsService::new(config, HttpClientFactory::new_default());
    settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                tmdb_base_url: format!("{}/tmdb", server.uri()),
                tvdb_base_url: format!("{}/tvdb", server.uri()),
                prefer_english_titles: true,
                tvmaze_enabled: false,
                ..Default::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("tmdb-key".to_string())),
            tvdb_api_key: Some(secrecy::SecretString::from("tvdb-key".to_string())),
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    // Seed Fribb mapping so refresh discovers AniList/AniDB/MAL IDs
    catalog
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

    // Create a TVDB-only show configured with TmdbEpisodeGroup + a manual alias and a metadata alias
    let show = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Frieren".to_string(),
            year: Some(2023),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            series_type: SeriesType::Anime,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbEpisodeGroup,
            tmdb_episode_group_id: Some("grp-arcs".to_string()),
            external_ids: vec![(ExternalIdProvider::Tvdb, "424536".to_string())],
            aliases: vec![
                UpsertAliasInput {
                    alias: "My Custom Alias".to_string(),
                    language: None,
                    source: "manual".to_string(),
                },
                UpsertAliasInput {
                    alias: "Old Auto Alias".to_string(),
                    language: None,
                    source: "tmdb".to_string(),
                },
            ],
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    let tmdb = settings.tmdb_client().await.unwrap();

    // Refresh 1: resolves TMDB via TVDB ID, fetches Episode Group, discovers AniList/AniDB/MAL + original_name alias!
    let refreshed = catalog
        .refresh_metadata_with_settings(show.id, &tmdb, None, None, None)
        .await
        .unwrap();
    assert_eq!(refreshed.seasons[0].name.as_deref(), Some("Arc 1"));
    assert_eq!(
        refreshed.seasons[0].episodes[0].title.as_deref(),
        Some("Arc Ep 1")
    );
    assert!(refreshed
        .external_ids
        .iter()
        .any(|e| e.provider == ExternalIdProvider::TmdbTv && e.external_id == "209867"));
    assert!(refreshed
        .external_ids
        .iter()
        .any(|e| e.provider == ExternalIdProvider::Anilist && e.external_id == "154587"));
    assert!(refreshed
        .aliases
        .iter()
        .any(|a| a.alias == "葬送のフリーレン" && a.source == "tmdb"));

    // Switch ordering to TvdbAired and refresh WITH settings -> uses TVDB /episodes/default/eng!
    catalog
        .update_media_item(
            show.id,
            crate::catalog::UpdateMediaItemInput {
                episode_ordering: Some(EpisodeOrdering::TvdbAired),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tvdb_refreshed = catalog
        .refresh_metadata_with_settings(show.id, &tmdb, None, None, Some(&settings))
        .await
        .unwrap();
    assert_eq!(
        tvdb_refreshed.seasons[0].episodes[0].title.as_deref(),
        Some("TVDB English Title")
    );
    assert_eq!(tvdb_refreshed.seasons[0].episodes[0].absolute_number, Some(1));

    // Rematch to 300001 -> resets episode_ordering = TmdbAired, clears group_id, purges non-manual aliases, keeps manual alias!
    let rematched = catalog
        .refresh_metadata_with_settings(show.id, &tmdb, Some(300001), None, None)
        .await
        .unwrap();
    let sd = rematched.series_details.unwrap();
    assert_eq!(sd.episode_ordering, EpisodeOrdering::TmdbAired);
    assert_eq!(sd.tmdb_episode_group_id, None);
    assert!(rematched
        .aliases
        .iter()
        .any(|a| a.alias == "My Custom Alias" && a.source == "manual"));
    assert!(!rematched
        .aliases
        .iter()
        .any(|a| a.alias == "Old Auto Alias" || a.alias == "葬送のフリーレン"));
    assert!(rematched
        .aliases
        .iter()
        .any(|a| a.alias == "Original New Show" && a.source == "tmdb"));
}

#[test]
fn detect_daily_series_distinguishes_daily_talk_from_weekly_and_scripted() {
    let mk_season = |dates: &[&str]| UpsertSeasonInput {
        season_number: 1,
        name: None,
        overview: None,
        poster_url: None,
        air_date: None,
        episodes: dates
            .iter()
            .enumerate()
            .map(|(i, d)| UpsertEpisodeInput {
                episode_number: (i + 1) as i32,
                tvdb_id: None,
                absolute_number: None,
                scene_season_number: None,
                scene_episode_number: None,
                scene_absolute_number: None,
                title: None,
                overview: None,
                air_date: Some((*d).to_string()),
                air_timestamp: None,
                runtime_mins: None,
            })
            .collect(),
    };

    // True daily talk show (Mon/Tue/Wed in same week) -> Daily
    let daily_seasons = vec![mk_season(&["2026-03-16", "2026-03-17", "2026-03-18"])];
    assert!(detect_daily_series(
        Some("Talk Show"),
        &["Talk".to_string()],
        &daily_seasons
    ));

    // Weekly talk show (1 ep/week like Last Week Tonight) -> NOT Daily
    let weekly_seasons = vec![mk_season(&["2026-03-01", "2026-03-08", "2026-03-15"])];
    assert!(!detect_daily_series(
        Some("Talk Show"),
        &["Talk".to_string()],
        &weekly_seasons
    ));

    // Scripted binge-drop (all eps on same day, not Talk/News) -> NOT Daily
    let binge_seasons = vec![mk_season(&["2026-03-01", "2026-03-01", "2026-03-01"])];
    assert!(!detect_daily_series(
        Some("Scripted"),
        &["Drama".to_string()],
        &binge_seasons
    ));
}
