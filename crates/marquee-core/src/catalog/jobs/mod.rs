//! Background job handlers for periodic metadata refresh and monitored collection sync.
//!
//! Owns `MetadataRefreshJobHandler`, `CollectionSyncJobHandler`, and `movie_meets_minimum_availability`.
//! Does *not* own single-item refresh logic (`catalog::refresh`) or dataset syncs (`catalog::sync_jobs`).
//! Invariants: uses portable SQLite/PostgreSQL priority ordering and runs external TMDB/TVDB calls outside DB write TXs.

mod collection_sync;
mod metadata_refresh;

use marquee_domain::MinimumAvailability;

pub use self::collection_sync::CollectionSyncJobHandler;
pub use self::metadata_refresh::MetadataRefreshJobHandler;

/// Evaluate whether a movie satisfies a collection's `MinimumAvailability` threshold.
pub(crate) fn movie_meets_minimum_availability(
    min_avail: MinimumAvailability,
    status: &str,
    in_cinemas_date: Option<&str>,
    digital_release_date: Option<&str>,
    physical_release_date: Option<&str>,
    today: &str,
) -> bool {
    fn clean(opt: Option<&str>) -> Option<&str> {
        opt.map(str::trim).filter(|s| !s.is_empty())
    }
    let in_cinemas = clean(in_cinemas_date);
    let digital = clean(digital_release_date);
    let physical = clean(physical_release_date);
    let is_released_status = status.trim().eq_ignore_ascii_case("released");

    match min_avail {
        MinimumAvailability::Announced => true,
        MinimumAvailability::InCinemas => {
            in_cinemas.is_some_and(|d| d <= today)
                || digital.is_some_and(|d| d <= today)
                || physical.is_some_and(|d| d <= today)
                || (in_cinemas.is_none()
                    && digital.is_none()
                    && physical.is_none()
                    && is_released_status)
        }
        MinimumAvailability::Released => {
            if digital.is_some_and(|d| d <= today) || physical.is_some_and(|d| d <= today) {
                return true;
            }
            if digital.is_some() || physical.is_some() {
                // Known digital/physical release date is still in the future.
                return false;
            }
            if let Some(cinemas) = in_cinemas {
                return cinemas <= today && is_released_status;
            }
            is_released_status
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use marquee_db::entities::{
        import_exclusions, jobs as jobs_entity, media_items, version_targets,
    };
    use marquee_domain::naming::MediaManagementConfig;
    use marquee_domain::{
        ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, QueueClass, SourceKind,
    };
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::acquisition::JOB_TARGET_SEARCH;
    use crate::catalog::{
        JOB_COLLECTION_SYNC, JOB_METADATA_REFRESH, UpdateCollectionInput, UpsertCollectionInput,
        UpsertCollectionPartInput, UpsertMovieInput,
    };
    use crate::crypto::SecretKey;
    use crate::jobs::EnqueueJobRequest;
    use crate::libraries::CreateLibraryInput;
    use crate::media_fs::save_media_management_config;
    use crate::runtime::AppRuntime;
    use crate::settings::{MetadataSettings, UpdateMetadataSettingsInput};

    async fn run_job_sync(rt: &Arc<AppRuntime>, kind: &str, payload: Value) -> Value {
        let enq = rt
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: kind.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: None,
                priority: 10,
                payload,
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await
            .unwrap();
        let dispatched = rt.jobs.dispatch_due_once(rt).await.unwrap();
        assert!(dispatched >= 1);
        for _ in 0..250 {
            let view = rt.jobs.get(enq.job_id).await.unwrap();
            if view.state == marquee_domain::JobState::Succeeded {
                return view.result.unwrap_or(Value::Null);
            }
            if view.state == marquee_domain::JobState::Failed {
                panic!("job failed: {:?}", view.error_message);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("job did not finish in time");
    }

    #[test]
    fn movie_meets_minimum_availability_checks_all_modes() {
        let today = "2025-06-15";
        // Announced accepts everything
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::Announced,
            "announced",
            Some("2026-01-01"),
            None,
            None,
            today
        ));
        // InCinemas accepts in-cinemas past date, rejects future-only
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::InCinemas,
            "released",
            Some("2025-06-01"),
            Some("2025-09-01"),
            None,
            today
        ));
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::InCinemas,
            "announced",
            Some("2025-07-01"),
            None,
            None,
            today
        ));
        // Released rejects future digital/physical even if in_cinemas is past
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "released",
            Some("2025-06-01"),
            Some("2025-09-01"),
            None,
            today
        ));
        assert!(movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "released",
            Some("2025-04-01"),
            Some("2025-06-10"),
            None,
            today
        ));
        assert!(!movie_meets_minimum_availability(
            MinimumAvailability::Released,
            "unknown",
            None,
            None,
            None,
            today
        ));
    }

    #[tokio::test]
    async fn collection_sync_stops_n_plus_1_storm_and_automates_monitored_collections() {
        let server = MockServer::start().await;
        let tmp = TempDir::new().unwrap();
        let movies_dir = tmp.path().join("movies");
        std::fs::create_dir_all(&movies_dir).unwrap();

        // Standalone movie (tmdb 100): must be queried AT MOST ONCE across 2 sync runs!
        Mock::given(method("GET"))
            .and(path("/movie/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 100,
                "title": "Standalone",
                "release_date": "2020-01-01",
                "status": "Released",
                "belongs_to_collection": null
            })))
            .expect(1)
            .mount(&server)
            .await;

        // Monitored collection 900 with 3 missing parts:
        // - 201: released, allowed -> added + target created (SourceKind::Collection)
        // - 202: in import_exclusions -> skipped
        // - 203: unreleased (digital 2099-01-01) -> skipped under Released
        Mock::given(method("GET"))
            .and(path("/collection/900"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 900,
                "name": "Test Trilogy",
                "parts": [
                    { "id": 201, "title": "Part One", "release_date": "2020-01-01" },
                    { "id": 202, "title": "Part Two Excluded", "release_date": "2021-01-01" },
                    { "id": 203, "title": "Part Three Future", "release_date": "2099-01-01" }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/201"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 201,
                "title": "Part One",
                "release_date": "2020-01-01",
                "status": "Released",
                "runtime": 120,
                "original_language": "en"
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/movie/203"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 203,
                "title": "Part Three Future",
                "release_date": "2099-01-01",
                "status": "Planned"
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let rt = Arc::new(AppRuntime::new(
            db.clone(),
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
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

        let lib = rt
            .libraries
            .create(CreateLibraryInput {
                name: "Movies".to_string(),
                media_type: MediaType::Movie,
                root_folders: vec![movies_dir.to_string_lossy().to_string()],
                default_quality_profile_id: None,
                default_daily_quality_profile_id: None,
                default_monitor_preset: MonitorPreset::All,
                default_minimum_availability: MinimumAvailability::Released,
                default_use_season_folders: false,
                monitor_on_scan: true,
                scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                enabled: true,
                is_default: false,
                default_tag_ids: Vec::new(),
            })
            .await
            .unwrap();

        // Seed standalone movie 100
        rt.catalog
            .upsert_movie(UpsertMovieInput {
                title: "Standalone".to_string(),
                year: Some(2020),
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
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "100".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        // Seed exclusion for movie 202
        let now = Utc::now().fixed_offset();
        db.write_tx(|tx| {
            Box::pin(async move {
                import_exclusions::ActiveModel {
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(Some(202)),
                    tvdb_id: Set(None),
                    title: Set("Part Two Excluded".to_string()),
                    year: Set(Some(2021)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, crate::error::CoreError>(())
            })
        })
        .await
        .unwrap();

        // Seed monitored collection 900 with search_on_add = true
        let col = rt
            .catalog
            .upsert_collection(UpsertCollectionInput {
                tmdb_id: 900,
                title: "Test Trilogy".to_string(),
                overview: None,
                poster_url: None,
                backdrop_url: None,
                parts: vec![UpsertCollectionPartInput {
                    tmdb_movie_id: 201,
                    title: "Part One".to_string(),
                    year: Some(2020),
                    poster_url: None,
                    release_date: Some("2020-01-01".to_string()),
                }],
            })
            .await
            .unwrap();
        rt.catalog
            .update_collection(
                col.summary.id,
                UpdateCollectionInput {
                    monitored: Some(true),
                    library_id: Some(Some(lib.id)),
                    root_folder_id: Some(Some(lib.root_folders[0].id)),
                    quality_profile_id: None,
                    minimum_availability: Some(MinimumAvailability::Released),
                    search_on_add: Some(true),
                },
            )
            .await
            .unwrap();

        // Enable read_only_mode first: target is created, but NO target_search job enqueued!
        let mm_cfg = MediaManagementConfig {
            read_only_mode: true,
            ..Default::default()
        };
        save_media_management_config(&rt.config_store, mm_cfg)
            .await
            .unwrap();

        let out1 = run_job_sync(&rt, JOB_COLLECTION_SYNC, json!({})).await;
        assert_eq!(out1["added_movies"], 1);
        assert_eq!(out1["searches_enqueued"], 0);

        // Verify Part One was created with SourceKind::Collection, Part Two & Three skipped
        let targets = version_targets::Entity::find()
            .all(db.read().conn())
            .await
            .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].source_kind, SourceKind::Collection.as_str());
        assert!(rt
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, "202")
            .await
            .unwrap()
            .is_none());
        assert!(rt
            .catalog
            .find_by_external_id(ExternalIdProvider::TmdbMovie, "203")
            .await
            .unwrap()
            .is_none());
        let search_jobs = jobs_entity::Entity::find()
            .filter(jobs_entity::Column::Kind.eq(JOB_TARGET_SEARCH))
            .all(db.read().conn())
            .await
            .unwrap();
        assert!(search_jobs.is_empty());

        // Second sync run: standalone movie 100 MUST NOT be re-queried (expect(1) above enforces this!)
        let out2 = run_job_sync(&rt, JOB_COLLECTION_SYNC, json!({})).await;
        assert_eq!(out2["added_movies"], 0);
    }

    #[tokio::test]
    async fn metadata_refresh_rotates_failing_items_to_back_via_failed_at() {
        let server = MockServer::start().await;

        // Movie 1 returns 404 (permanent failure, no retry sleep); Movie 2 returns 200 (succeeds)
        Mock::given(method("GET"))
            .and(path("/movie/1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/movie/2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 2,
                "title": "Healthy Movie",
                "release_date": "2024-01-01",
                "status": "Released"
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let rt = Arc::new(AppRuntime::new(
            db.clone(),
            Arc::new(SecretKey::ephemeral_for_tests()),
        ));
        rt.settings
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

        let bad = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: "Bad Movie".to_string(),
                year: Some(2020),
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
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "1".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();
        let good = rt
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: "Healthy Movie".to_string(),
                year: Some(2024),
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
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "2".to_string())],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();

        // Run 1 with limit=1 picks Bad Movie (lower ID), which fails and stamps metadata_refresh_failed_at
        let out1 = run_job_sync(&rt, JOB_METADATA_REFRESH, json!({ "limit": 1 })).await;
        assert_eq!(out1["failed"], 1);
        assert_eq!(out1["refreshed"], 0);

        let bad_row = media_items::Entity::find_by_id(bad.id.as_i64())
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(bad_row.metadata_refresh_failed_at.is_some());

        // Run 2 with limit=1 MUST pick Healthy Movie instead of starving on Bad Movie!
        let out2 = run_job_sync(&rt, JOB_METADATA_REFRESH, json!({ "limit": 1 })).await;
        assert_eq!(out2["refreshed"], 1);
        assert_eq!(out2["failed"], 0);

        let good_row = media_items::Entity::find_by_id(good.id.as_i64())
            .one(db.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(good_row.last_metadata_sync_at.is_some());
        assert!(good_row.metadata_refresh_failed_at.is_none());
    }
}
