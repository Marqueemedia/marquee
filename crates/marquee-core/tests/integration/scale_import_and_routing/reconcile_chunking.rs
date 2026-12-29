//! Fast DB-only regression guard for multi-chunk routing reconciliation & read models.
//!
//! Inserts >1,000 movies and targets directly in a single SQLite transaction (zero file I/O)
//! so `RoutingService::preview_reconcile` crosses multiple `ROUTING_BATCH_CHUNK_SIZE` (500)
//! chunks and exceeds SQLite's historical 999 bind-parameter limit across `media_items`,
//! `media_item_genres`, sibling `version_targets`, and `version_target_tags` hydration.

use chrono::Utc;
use marquee_db::entities::{
    genres, media_item_genres, media_items, version_target_tags, version_targets,
};
use marquee_domain::VersionTargetId;
use sea_orm::{ActiveModelTrait, Set};

use super::*;

#[tokio::test]
async fn preview_reconcile_hydrates_items_genres_tags_and_siblings_across_sql_chunks() {
    // 1,050 items spans 3 chunks of `ROUTING_BATCH_CHUNK_SIZE = 500` (500 + 500 + 50)
    // and exceeds SQLite's historical 999-parameter `IN (...)` bind limit.
    const TOTAL_MOVIES: usize = 1_050;
    const ITEM_ID_BASE: i64 = 10_000;
    const TARGET_ID_BASE: i64 = 20_000;
    const SIBLING_ID_BASE: i64 = 30_000;
    // One matching movie in each of the 3 chunks also gets an existing colliding sibling in
    // the destination library to prove sibling hydration works across chunk boundaries.
    const SIBLING_INDICES: [usize; 3] = [0, 500, 1_000];

    let (dir, rt) = test_runtime("reconcile_chunking.sqlite", true).await;
    let (movie_all_prof, _, _, _) = create_profiles(&rt).await;

    let (mov_std, mov_std_rf) = create_library_with_root(
        &rt,
        &dir,
        "Movies",
        "movies-std",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;
    let (mov_anime, mov_anime_rf) = create_library_with_root(
        &rt,
        &dir,
        "Anime Movies",
        "movies-anime",
        MediaType::Movie,
        Some(movie_all_prof),
        false,
    )
    .await;

    let route_tag = rt.tags.create("anime-chunk-route").await.unwrap();
    let now = Utc::now().fixed_offset();

    let animation_genre_id: i64 = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let genre = genres::ActiveModel {
                    name: Set("Animation".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let genre_id = genre.id;

                let mut item_rows = Vec::with_capacity(TOTAL_MOVIES);
                let mut genre_rows = Vec::with_capacity(TOTAL_MOVIES / 2);
                let mut target_rows = Vec::with_capacity(TOTAL_MOVIES + SIBLING_INDICES.len());
                let mut tag_rows = Vec::with_capacity(TOTAL_MOVIES / 2);

                for i in 0..TOTAL_MOVIES {
                    let item_id = ITEM_ID_BASE + i as i64;
                    let target_id = TARGET_ID_BASE + i as i64;
                    let is_match = i % 2 == 0;
                    let year = 1990 + (i as i32 % 35);
                    let title = format!("Chunk Film {:04}", i + 1);
                    let folder = format!("{title} ({year})");

                    item_rows.push(media_items::ActiveModel {
                        id: Set(item_id),
                        media_type: Set(MediaType::Movie.as_str().to_string()),
                        title: Set(title.clone()),
                        original_title: Set(None),
                        sort_title: Set(title.to_lowercase()),
                        year: Set(Some(year)),
                        overview: Set(None),
                        status: Set("Released".to_string()),
                        poster_url: Set(None),
                        backdrop_url: Set(None),
                        runtime_mins: Set(Some(110)),
                        content_rating: Set(Some("PG-13".to_string())),
                        tmdb_rating: Set(None),
                        tmdb_votes: Set(None),
                        imdb_rating: Set(None),
                        imdb_votes: Set(None),
                        original_language: Set(Some(
                            if is_match { "ja" } else { "en" }.to_string(),
                        )),
                        collection_id: Set(None),
                        last_metadata_sync_at: Set(None),
                        metadata_refresh_failed_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                    });

                    target_rows.push(version_targets::ActiveModel {
                        id: Set(target_id),
                        media_item_id: Set(item_id),
                        library_id: Set(mov_std.id.as_i64()),
                        root_folder_id: Set(mov_std_rf.id.as_i64()),
                        label: Set("Default".to_string()),
                        folder_path: Set(folder.clone()),
                        quality_profile_id: Set(Some(movie_all_prof.as_i64())),
                        monitored: Set(true),
                        monitor_preset: Set(MonitorPreset::All.as_str().to_string()),
                        monitor_new_items: Set("all".to_string()),
                        edition: Set(None),
                        preferred_language: Set(None),
                        minimum_availability: Set(
                            MinimumAvailability::Released.as_str().to_string(),
                        ),
                        use_season_folders: Set(false),
                        source_kind: Set(SourceKind::Manual.as_str().to_string()),
                        file_count: Set(1),
                        total_size_bytes: Set(1_000_000),
                        monitored_episode_count: Set(0),
                        available_episode_count: Set(0),
                        missing_monitored_count: Set(0),
                        best_resolution: Set(Some("1080p".to_string())),
                        best_hdr: Set(None),
                        cutoff_met: Set(true),
                        last_searched_at: Set(None),
                        routing_mode: Set(RoutingMode::Auto.as_str().to_string()),
                        routed_by_rule_id: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                    });

                    if is_match {
                        genre_rows.push(media_item_genres::ActiveModel {
                            media_item_id: Set(item_id),
                            genre_id: Set(genre_id),
                        });
                        tag_rows.push(version_target_tags::ActiveModel {
                            version_target_id: Set(target_id),
                            tag_id: Set(route_tag.id.as_i64()),
                        });
                    }
                }

                // Add an existing destination sibling in each of the 3 chunks to verify
                // sibling lookup & collision detection across chunk boundaries.
                for (slot, &idx) in SIBLING_INDICES.iter().enumerate() {
                    let item_id = ITEM_ID_BASE + idx as i64;
                    let year = 1990 + (idx as i32 % 35);
                    let folder = format!("Chunk Film {:04} ({year})", idx + 1);
                    target_rows.push(version_targets::ActiveModel {
                        id: Set(SIBLING_ID_BASE + slot as i64),
                        media_item_id: Set(item_id),
                        library_id: Set(mov_anime.id.as_i64()),
                        root_folder_id: Set(mov_anime_rf.id.as_i64()),
                        label: Set("Anime".to_string()),
                        folder_path: Set(folder),
                        quality_profile_id: Set(Some(movie_all_prof.as_i64())),
                        monitored: Set(true),
                        monitor_preset: Set(MonitorPreset::All.as_str().to_string()),
                        monitor_new_items: Set("all".to_string()),
                        edition: Set(None),
                        preferred_language: Set(None),
                        minimum_availability: Set(
                            MinimumAvailability::Released.as_str().to_string(),
                        ),
                        use_season_folders: Set(false),
                        source_kind: Set(SourceKind::Manual.as_str().to_string()),
                        file_count: Set(1),
                        total_size_bytes: Set(1_000_000),
                        monitored_episode_count: Set(0),
                        available_episode_count: Set(0),
                        missing_monitored_count: Set(0),
                        best_resolution: Set(Some("1080p".to_string())),
                        best_hdr: Set(None),
                        cutoff_met: Set(true),
                        last_searched_at: Set(None),
                        routing_mode: Set(RoutingMode::Auto.as_str().to_string()),
                        routed_by_rule_id: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                    });
                }

                // Batch insert in small slices so multi-column INSERTs stay well under SQLite's bind cap.
                for chunk in item_rows.chunks(100) {
                    media_items::Entity::insert_many(chunk.to_vec())
                        .exec(tx)
                        .await?;
                }
                for chunk in genre_rows.chunks(250) {
                    media_item_genres::Entity::insert_many(chunk.to_vec())
                        .exec(tx)
                        .await?;
                }
                for chunk in target_rows.chunks(100) {
                    version_targets::Entity::insert_many(chunk.to_vec())
                        .exec(tx)
                        .await?;
                }
                for chunk in tag_rows.chunks(250) {
                    version_target_tags::Entity::insert_many(chunk.to_vec())
                        .exec(tx)
                        .await?;
                }

                Ok::<i64, sea_orm::DbErr>(genre_id)
            })
        })
        .await
        .unwrap();

    // Rule requires language + genre + tag so matching proves every chunked table was hydrated.
    let rule = rt
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: "Anime Chunk Rule".to_string(),
            priority: Some(10),
            enabled: true,
            media_type: MediaType::Movie,
            target_library_id: mov_anime.id,
            target_root_folder_id: mov_anime_rf.id,
            default_label: Some("Anime".to_string()),
            conditions: RoutingConditions {
                genre_ids: vec![GenreId::new(animation_genre_id)],
                tag_ids: vec![route_tag.id],
                original_languages: vec!["ja".to_string()],
                ..Default::default()
            },
            relocate_on_import: true,
            auto_move_on_retag: false,
            import_conflict_policy: ImportConflictPolicy::WarnKeepCurrent,
            apply_to_unified_arr: false,
        })
        .await
        .unwrap();

    let previews = rt
        .routing
        .preview_reconcile(ReconcilePreviewFilter {
            library_id: Some(mov_std.id),
            media_type: Some(MediaType::Movie),
            include_pinned: false,
        })
        .await
        .unwrap();

    assert_eq!(previews.len(), TOTAL_MOVIES / 2);

    let by_target_id: HashMap<VersionTargetId, _> = previews
        .iter()
        .map(|p| (p.version_target_id, p))
        .collect();

    // Spot-check chunk boundaries: chunk 1 (0, 498), chunk 2 (500, 998), chunk 3 (1000, 1048).
    for idx in [0usize, 498, 500, 998, 1_000, 1_048] {
        let vt_id = VersionTargetId::new(TARGET_ID_BASE + idx as i64);
        let p = by_target_id
            .get(&vt_id)
            .unwrap_or_else(|| panic!("expected matching movie idx {idx} in reconcile preview"));
        assert_eq!(p.matched_rule_id, rule.id);
        assert_eq!(p.dest_library_id, mov_anime.id);
        assert_eq!(p.dest_root_folder_id, mov_anime_rf.id);

        if SIBLING_INDICES.contains(&idx) {
            assert_eq!(
                p.existing_siblings.len(),
                1,
                "expected destination sibling hydrated for boundary idx {idx}"
            );
            assert_ne!(
                p.collision.level,
                CollisionLevel::None,
                "expected collision detected for boundary idx {idx}"
            );
        } else {
            assert!(
                p.existing_siblings.is_empty(),
                "expected no siblings for idx {idx}"
            );
            assert_eq!(p.collision.level, CollisionLevel::None);
        }
    }

    // Odd boundary indices should never appear in drift previews.
    for idx in [1usize, 499, 501, 999, 1_001, 1_049] {
        let vt_id = VersionTargetId::new(TARGET_ID_BASE + idx as i64);
        assert!(
            !by_target_id.contains_key(&vt_id),
            "unexpected non-matching movie idx {idx} in reconcile preview"
        );
    }

    // Verify ReadModelService browse & dashboard aggregate cleanly over >1,000 rows too.
    let browse = rt
        .read_models
        .browse(LibraryBrowseQuery {
            library_id: Some(mov_std.id),
            page: Some(42),
            page_size: Some(25),
            include_facets: true,
            include_scrubber: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(browse.total, TOTAL_MOVIES as u64);
    assert_eq!(browse.items.len(), 25);

    let dash = rt.read_models.dashboard().await.unwrap();
    assert_eq!(dash.total_movies, TOTAL_MOVIES as u64);
    assert_eq!(dash.total_targets, (TOTAL_MOVIES + SIBLING_INDICES.len()) as u64);
}
