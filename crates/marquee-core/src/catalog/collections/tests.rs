//! Unit tests for catalog collection upsert, TMDB sync, and enrichment.
//!
//! Exercises `CatalogService` collection methods against an isolated SQLite DB.
//! Does *not* own background collection job tests (`catalog::jobs`).
//! Invariant: tests run offline using wiremock/local fixtures only.

use marquee_domain::ExternalIdProvider;

use crate::catalog::{UpsertCollectionInput, UpsertCollectionPartInput, UpsertMovieInput};
use crate::catalog::*;
use crate::error::CoreError;
use crate::events::EventBus;

#[tokio::test]
async fn collection_checked_at_stops_repolling_standalone_movies() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db, EventBus::new());

    let m1 = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Standalone Movie A".to_string(),
            year: Some(2022),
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
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "5001".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();
    let m2 = catalog
        .upsert_movie(UpsertMovieInput {
            title: "Standalone Movie B".to_string(),
            year: Some(2023),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(105),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(ExternalIdProvider::TmdbMovie, "5002".to_string())],
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    let before = catalog.list_unlinked_movie_tmdb_ids().await.unwrap();
    assert_eq!(before, vec![5001, 5002]);

    // Stamp m1 as checked (even though collection_id remains NULL)
    catalog
        .mark_movies_collection_checked(&[m1.id])
        .await
        .unwrap();

    let after = catalog.list_unlinked_movie_tmdb_ids().await.unwrap();
    assert_eq!(after, vec![5002]);

    // Stamp m2 as checked -> zero unchecked movies left
    catalog
        .mark_movies_collection_checked(&[m2.id])
        .await
        .unwrap();
    assert!(catalog.list_unlinked_movie_tmdb_ids().await.unwrap().is_empty());
}

#[tokio::test]
async fn upsert_collection_rejects_unsafe_image_urls() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db, EventBus::new());

    let err_poster = catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 9001,
            title: "Unsafe Poster Collection".to_string(),
            overview: None,
            poster_url: Some("javascript:alert(1)".to_string()),
            backdrop_url: None,
            parts: Vec::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(err_poster, CoreError::Validation { .. }));

    let err_part = catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: 9002,
            title: "Unsafe Part Collection".to_string(),
            overview: None,
            poster_url: Some("https://image.tmdb.org/t/p/w500/col.jpg".to_string()),
            backdrop_url: None,
            parts: vec![UpsertCollectionPartInput {
                tmdb_movie_id: 123,
                title: "Part 1".to_string(),
                year: Some(2024),
                poster_url: Some("data:image/png;base64,AAAA".to_string()),
                release_date: None,
            }],
        })
        .await
        .unwrap_err();
    assert!(matches!(err_part, CoreError::Validation { .. }));
}
