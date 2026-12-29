//! Unit tests for episode synchronization, ghost pruning, and anime correlation updates.
//!
//! Exercises `CatalogService` episode write/query paths on an isolated SQLite DB.
//! Does *not* own remote metadata client tests (`marquee-integrations`).
//! Invariant: verifies air_timestamp clearing, protected download links, and XEM field resets.

use chrono::{TimeZone, Utc};
use marquee_db::entities::{
    libraries, media_file_episodes, media_files, root_folders, version_targets,
};
use marquee_domain::{EpisodeOrdering, MediaType, SeriesType};
use marquee_integrations::metadata::{AniListNextAiring, AnimeCourContext, XemEpisodeMapping};
use sea_orm::{ActiveModelTrait, Set};

use super::*;
use crate::catalog::UpsertSeriesInput;
use crate::catalog::*;
use crate::error::CoreError;
use crate::events::EventBus;

#[tokio::test]
async fn sync_clears_stale_air_timestamp_and_prunes_unlinked_ghost_episodes_only() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db.clone(), EventBus::new());
    let show = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Series,
            title: "Ghost Episode Show".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: Vec::new(),
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    let old_ts = Utc.with_ymd_and_hms(2025, 5, 1, 20, 0, 0).unwrap();
    catalog
        .sync_seasons_and_episodes(
            show.id,
            vec![
                UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-05-01".to_string()),
                    episodes: vec![
                        UpsertEpisodeInput {
                            episode_number: 1,
                            tvdb_id: None,
                            absolute_number: Some(1),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Ep 1".to_string()),
                            overview: None,
                            air_date: Some("2025-05-01".to_string()),
                            air_timestamp: Some(old_ts),
                            runtime_mins: Some(45),
                        },
                        UpsertEpisodeInput {
                            episode_number: 2,
                            tvdb_id: None,
                            absolute_number: Some(2),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Ghost Unlinked".to_string()),
                            overview: None,
                            air_date: Some("2025-05-08".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(45),
                        },
                        UpsertEpisodeInput {
                            episode_number: 3,
                            tvdb_id: None,
                            absolute_number: Some(3),
                            scene_season_number: None,
                            scene_episode_number: None,
                            scene_absolute_number: None,
                            title: Some("Linked Protected".to_string()),
                            overview: None,
                            air_date: Some("2025-05-15".to_string()),
                            air_timestamp: None,
                            runtime_mins: Some(45),
                        },
                    ],
                },
                UpsertSeasonInput {
                    season_number: 2,
                    name: Some("Ghost Season 2".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(4),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ghost S2E1".to_string()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: None,
                    }],
                },
            ],
            None,
        )
        .await
        .unwrap();

    // Link S01E03 to a media_file so pruning MUST keep it.
    let detail_before = catalog.get_item(show.id).await.unwrap();
    let ep3_id = detail_before.seasons[0].episodes[2].id.as_i64();
    let now = Utc::now().fixed_offset();
    db.write_tx(|tx| {
        Box::pin(async move {
            let lib = libraries::ActiveModel {
                name: Set("TV".to_string()),
                media_type: Set("series".to_string()),
                default_quality_profile_id: Set(None),
                default_monitor_preset: Set("all".to_string()),
                default_minimum_availability: Set("released".to_string()),
                default_use_season_folders: Set(true),
                monitor_on_scan: Set(true),
                scan_quality_profile_mode: Set("none".to_string()),
                scan_quality_profile_id: Set(None),
                scan_label_mode: Set("auto".to_string()),
                scan_custom_label: Set(None),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            let rf = root_folders::ActiveModel {
                library_id: Set(lib.id),
                path: Set("/tv".to_string()),
                created_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            let vt = version_targets::ActiveModel {
                media_item_id: Set(show.id.as_i64()),
                library_id: Set(lib.id),
                root_folder_id: Set(rf.id),
                label: Set("Default".to_string()),
                folder_path: Set("Ghost Episode Show".to_string()),
                quality_profile_id: Set(None),
                monitored: Set(true),
                monitor_preset: Set("all".to_string()),
                edition: Set(None),
                minimum_availability: Set("released".to_string()),
                use_season_folders: Set(true),
                source_kind: Set("manual".to_string()),
                routing_mode: Set("auto".to_string()),
                routed_by_rule_id: Set(None),
                file_count: Set(1),
                total_size_bytes: Set(1000),
                monitored_episode_count: Set(0),
                available_episode_count: Set(0),
                missing_monitored_count: Set(0),
                best_resolution: Set(None),
                best_hdr: Set(None),
                cutoff_met: Set(false),
                created_at: Set(now),
                updated_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            let mf = media_files::ActiveModel {
                version_target_id: Set(vt.id),
                relative_path: Set("Season 01/S01E03.mkv".to_string()),
                size_bytes: Set(1000),
                discovered_at: Set(now),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            media_file_episodes::ActiveModel {
                media_file_id: Set(mf.id),
                episode_id: Set(ep3_id),
            }
            .insert(tx)
            .await?;
            Ok::<_, CoreError>(())
        })
    })
    .await
    .unwrap();

    // Resync with prune_missing = true: S01E01 rescheduled (air_date changed, air_ts = None),
    // S01E02 & S02 removed upstream.
    let show_id = show.id;
    db.write_tx_retry(|tx| {
        Box::pin(async move {
            let lock_key = format!("catalog:media:{}", show_id.as_i64());
            let lock_refs = [lock_key.as_str()];
            marquee_db::acquire_tx_advisory_locks(tx, &lock_refs).await?;
            let ep_lock = SeriesEpisodesLock::from_acquired_keys(
                tx,
                show_id,
                std::collections::HashSet::new(),
                &lock_refs,
            );
            sync_seasons_and_episodes_unlocked_tx(
                tx,
                &ep_lock,
                vec![UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".to_string()),
                    overview: None,
                    poster_url: None,
                    air_date: Some("2025-05-01".to_string()),
                    episodes: vec![UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2025-05-10".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                }],
                None,
                Utc::now(),
                true,
                false,
            )
            .await
            .map(|(summary, _)| summary)
        })
    })
    .await
    .unwrap();

    let after = catalog.get_item(show.id).await.unwrap();
    // Empty stale Season 2 was pruned
    assert_eq!(after.seasons.len(), 1);
    assert_eq!(after.seasons[0].season_number, 1);
    // S01E02 was pruned; S01E01 + file-linked S01E03 remain
    let ep_nums: Vec<i32> = after.seasons[0]
        .episodes
        .iter()
        .map(|e| e.episode_number)
        .collect();
    assert_eq!(ep_nums, vec![1, 3]);
    // S01E01 stale air_timestamp was cleared on reschedule
    assert_eq!(after.seasons[0].episodes[0].air_date.as_deref(), Some("2025-05-10"));
    assert!(after.seasons[0].episodes[0].air_timestamp.is_none());
}

#[tokio::test]
async fn anime_correlation_clears_stale_xem_scene_fields_and_updates_delayed_air_time() {
    let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
    let catalog = CatalogService::new(db, EventBus::new());
    let anime = catalog
        .upsert_series(UpsertSeriesInput {
            media_type: MediaType::Anime,
            title: "Delayed Anime".to_string(),
            year: Some(2025),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(24),
            content_rating: None,
            original_language: Some("ja".to_string()),
            series_type: SeriesType::Anime,
            broadcast_type: None,
            network_name: None,
            episode_ordering: EpisodeOrdering::TvdbAired,
            tmdb_episode_group_id: None,
            external_ids: Vec::new(),
            aliases: Vec::new(),
            genres: Vec::new(),
            synced_now: false,
        })
        .await
        .unwrap();

    let initial_ts = Utc.with_ymd_and_hms(2025, 4, 6, 14, 0, 0).unwrap();
    catalog
        .sync_seasons_and_episodes(
            anime.id,
            vec![UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2025-04-06".to_string()),
                episodes: vec![
                    UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: Some(2),
                        scene_episode_number: Some(99),
                        scene_absolute_number: Some(99),
                        title: Some("Ep 1".to_string()),
                        overview: None,
                        air_date: Some("2025-04-06".to_string()),
                        air_timestamp: Some(initial_ts),
                        runtime_mins: Some(24),
                    },
                    UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: Some(2),
                        scene_episode_number: Some(100),
                        scene_absolute_number: Some(100),
                        title: Some("Ep 2".to_string()),
                        overview: None,
                        air_date: Some("2025-04-13".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(24),
                    },
                ],
            }],
            None,
        )
        .await
        .unwrap();

    // Fresh non-empty XEM set maps ONLY S01E02 -> scene S01E02 (so S01E01's stale scene_99 MUST clear!)
    let delayed_ts = Utc.with_ymd_and_hms(2025, 4, 7, 16, 30, 0).unwrap();
    catalog
        .apply_anime_episode_correlation_detailed(
            anime.id,
            &[XemEpisodeMapping {
                tvdb_season: Some(1),
                tvdb_episode: Some(2),
                tvdb_absolute: Some(2),
                scene_season: Some(1),
                scene_episode: Some(2),
                scene_absolute: Some(2),
                anidb_season: None,
                anidb_episode: None,
                anidb_absolute: None,
            }],
            &[AnimeCourContext {
                anilist_id: 12345,
                season_tmdb: Some(1),
                season_tvdb: Some(1),
                episode_count: Some(12),
                next_airing: Some(AniListNextAiring {
                    episode: 1,
                    airing_at: delayed_ts.timestamp(),
                }),
                verified_season_one: true,
            }],
            Some(EpisodeOrdering::TvdbAired),
        )
        .await
        .unwrap();

    let after = catalog.get_item(anime.id).await.unwrap();
    let ep1 = &after.seasons[0].episodes[0];
    let ep2 = &after.seasons[0].episodes[1];
    assert_eq!(ep1.scene_season_number, None);
    assert_eq!(ep1.scene_episode_number, None);
    assert_eq!(ep1.scene_absolute_number, None);
    assert_eq!(ep1.air_timestamp, Some(delayed_ts));
    assert_eq!(ep2.scene_season_number, Some(1));
    assert_eq!(ep2.scene_episode_number, Some(2));
}
