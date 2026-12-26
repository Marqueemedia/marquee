//! Unit tests for media item upserts, manual edits, and image URL validation.
//!
//! Exercises `CatalogService` upsert and update invariants against an isolated SQLite DB.
//! Does *not* own read-only browse/query tests (`catalog::media_queries`).
//! Invariant: validates ordering-change sync invalidation and external ID deduplication.

use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaType, SeriesType};

use super::*;
use crate::catalog::*;
use crate::events::EventBus;

#[tokio::test]
async fn upsert_movie_and_series_merge_non_destructively_on_secondary_updates() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db, EventBus::new());

    // 1. Movie: initial rich upsert, followed by sparse secondary upsert (e.g., Arr v3 / scanner)
    let m1 = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: Some(2001),
            overview: Some("A magical bathhouse".to_string()),
            status: Some("released".to_string()),
            poster_url: Some("https://img/p.jpg".to_string()),
            backdrop_url: Some("https://img/b.jpg".to_string()),
            runtime_mins: Some(125),
            content_rating: Some("PG".to_string()),
            original_language: Some("ja".to_string()),
            collection_id: None,
            in_cinemas_date: Some("2001-07-20".to_string()),
            digital_release_date: Some("2002-01-01".to_string()),
            physical_release_date: Some("2002-07-19".to_string()),
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
            aliases: Vec::new(),
            genres: vec!["Animation".to_string(), "Fantasy".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();

    let m2 = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Spirited Away".to_string(),
            year: None,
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "129".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    assert_eq!(m1.id, m2.id);
    assert_eq!(m2.original_language.as_deref(), Some("ja"));
    assert_eq!(m2.poster_url.as_deref(), Some("https://img/p.jpg"));
    assert_eq!(m2.backdrop_url.as_deref(), Some("https://img/b.jpg"));
    assert_eq!(m2.runtime_mins, Some(125));
    assert_eq!(m2.content_rating.as_deref(), Some("PG"));
    assert_eq!(m2.status, "released");
    assert_eq!(m2.genres.len(), 2);
    let md = m2.movie_details.unwrap();
    assert_eq!(md.in_cinemas_date.as_deref(), Some("2001-07-20"));
    assert_eq!(md.digital_release_date.as_deref(), Some("2002-01-01"));
    assert_eq!(md.physical_release_date.as_deref(), Some("2002-07-19"));

    // 2. Series: initial rich upsert with custom ordering & episode group, followed by sparse upsert
    let s1 = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Frieren".to_string(),
            year: Some(2023),
            overview: Some("Elf mage journey".to_string()),
            status: Some("continuing".to_string()),
            poster_url: Some("https://img/f.jpg".to_string()),
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: Some("TV-14".to_string()),
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Anime,
            broadcast_type: Some("broadcast".to_string()),
            network_name: Some("Nippon TV".to_string()),
            episode_ordering: EpisodeOrdering::TmdbEpisodeGroup,
            tmdb_episode_group_id: Some("grp123".to_string()),
            external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
            aliases: Vec::new(),
            genres: vec!["Animation".to_string(), "Adventure".to_string()],
            synced_now: true,
        })
        .await
        .unwrap();

    let s2 = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Frieren".to_string(),
            year: None,
            overview: None,
            status: None,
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
            external_ids: vec![(ExternalIdProvider::TmdbTv, "209867".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    assert_eq!(s1.id, s2.id);
    assert_eq!(s2.original_language.as_deref(), Some("ja"));
    assert_eq!(s2.genres.len(), 2);
    let sd = s2.series_details.unwrap();
    assert_eq!(sd.series_type, SeriesType::Anime);
    assert_eq!(sd.broadcast_type.as_deref(), Some("broadcast"));
    assert_eq!(sd.network_name.as_deref(), Some("Nippon TV"));
    assert_eq!(sd.episode_ordering, EpisodeOrdering::TmdbEpisodeGroup);
    assert_eq!(sd.tmdb_episode_group_id.as_deref(), Some("grp123"));
}

#[tokio::test]
async fn media_item_image_urls_reject_unsafe_schemes_and_control_chars() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db, EventBus::new());

    for bad in [
        "javascript:alert(1)",
        "data:image/svg+xml,<svg/>",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "//evil.example/poster.jpg",
        "https://img.example/poster.jpg\nX-Inject: 1",
    ] {
        let err = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Bad URL Movie".to_string(),
                year: Some(2024),
                overview: None,
                status: None,
                poster_url: Some(bad.to_string()),
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: Vec::new(),
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, CoreError::Validation { .. }),
            "expected validation error for {bad}, got {err:?}"
        );
    }

    let created = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Valid URL Movie".to_string(),
            year: Some(2024),
            overview: None,
            status: None,
            poster_url: Some("https://image.tmdb.org/t/p/w500/ok.jpg".to_string()),
            backdrop_url: Some("http://cdn.local/bg.jpg".to_string()),
            runtime_mins: None,
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: Vec::new(),
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();
    assert_eq!(
        created.poster_url.as_deref(),
        Some("https://image.tmdb.org/t/p/w500/ok.jpg")
    );

    // update_media_item also rejects javascript:/data:
    let upd_err = catalog
        .update_media_item(
            created.id,
            UpdateMediaItemInput {
                backdrop_url: Some(Some("data:text/html,evil".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(upd_err, CoreError::Validation { .. }));
}
