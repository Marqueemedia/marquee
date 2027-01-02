//! Unit and dual-database parity tests for `bootstrap`.
//!
//! Verifies idempotent default seeding, preserved non-system role revocations, Simple stage-group
//! backfill, series rollup healing, blank `instance_client_id` repair, and PostgreSQL schedule
//! count derived directly from `ALL_JOB_SPECS` (H-4).

use marquee_db::entities::{
    episodes, libraries, media_file_episodes, media_files, media_items, quality_profile_items,
    quality_profiles, root_folders, seasons, settings, version_target_episodes, version_targets,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};
use tempfile::TempDir;

use super::*;

#[tokio::test]
async fn bootstrap_sets_achievable_advanced_cutoffs_housekeeping_and_staggered_daily_schedules() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("bootstrap_test.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = connect_migrate_and_bootstrap(&url).await.unwrap();

    // Re-running bootstrap_defaults must be idempotent.
    bootstrap_defaults(&pools).await.unwrap();
    assert_eq!(
        roles::Entity::find()
            .count(pools.read().conn())
            .await
            .unwrap(),
        5
    );

    let profiles = quality_profiles::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    let mode_of = |name: &str| {
        profiles
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.mode.as_str())
    };
    assert_eq!(mode_of("Movies — 1080p"), Some("simple"));
    assert_eq!(mode_of("Movies — 4K HDR"), Some("simple"));
    assert_eq!(mode_of("Watch ASAP (Movies)"), Some("simple"));
    assert_eq!(mode_of("TV — Weekly 1080p"), Some("simple"));
    assert_eq!(mode_of("TV — Daily & Broadcast"), Some("simple"));
    // Legacy Advanced profiles must not be seeded on fresh installs.
    assert!(mode_of("HD-1080p").is_none());
    assert!(mode_of("Ultra-HD (4K HDR)").is_none());

    // Confirm Movies — 1080p keeps Remux-1080p disabled and TV — Daily & Broadcast uses Fast HD.
    let movies_1080p = profiles.iter().find(|p| p.name == "Movies — 1080p").unwrap();
    let m_items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(movies_1080p.id))
        .all(pools.read().conn())
        .await
        .unwrap();
    assert!(
        !m_items
            .iter()
            .find(|i| i.quality_name == "Remux-1080p")
            .unwrap()
            .allowed,
        "Movies — 1080p must keep Remux-1080p unchecked by default"
    );

    let tv_daily = profiles
        .iter()
        .find(|p| p.name == "TV — Daily & Broadcast")
        .unwrap();
    let d_items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(tv_daily.id))
        .all(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(
        d_items
            .iter()
            .find(|i| i.quality_name == "HDTV-720p")
            .and_then(|i| i.group_name.as_deref()),
        Some("Fast HD"),
        "TV — Daily & Broadcast must preserve Fast HD stage group after bootstrap repair"
    );
    assert_eq!(
        d_items
            .iter()
            .find(|i| i.quality_name == "Bluray-720p")
            .and_then(|i| i.group_name.as_deref()),
        Some("Fast HD"),
        "TV — Daily & Broadcast Fast HD group must remain contiguous across Bluray-720p"
    );

    let schedules = job_schedules::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    let expected_scheduled = crate::jobs::ALL_JOB_SPECS
        .iter()
        .filter(|s| s.default_interval_secs.is_some())
        .count();
    assert_eq!(schedules.len(), expected_scheduled);
    assert!(
        schedules
            .iter()
            .any(|s| s.task_key == "housekeeping_pruning" && s.interval_secs == 86_400),
        "expected daily housekeeping_pruning schedule"
    );
    assert!(
        schedules
            .iter()
            .any(|s| s.task_key == "process_delayed_grabs"),
        "expected process_delayed_grabs schedule"
    );
    assert!(
        schedules
            .iter()
            .any(|s| s.task_key == "imdb_ratings_sync" && s.interval_secs == 604_800),
        "expected weekly imdb_ratings_sync schedule"
    );

    let anime_sync = schedules
        .iter()
        .find(|s| s.task_key == "anime_mapping_sync")
        .expect("expected anime_mapping_sync schedule");
    assert_eq!(anime_sync.interval_secs, 86_400);
    assert!(
        anime_sync.next_run_at <= (Utc::now() + chrono::Duration::minutes(2)).fixed_offset(),
        "fresh install must schedule anime_mapping_sync quickly instead of waiting 24h"
    );

    let mut daily_next_runs: Vec<i64> = schedules
        .iter()
        .filter(|s| s.interval_secs == 86_400 && s.task_key != "anime_mapping_sync")
        .map(|s| s.next_run_at.timestamp())
        .collect();
    daily_next_runs.sort_unstable();
    assert!(daily_next_runs.len() >= 8);
    for pair in daily_next_runs.windows(2) {
        assert_eq!(
            pair[1] - pair[0],
            1800,
            "daily schedules must be staggered by 30 minutes"
        );
    }
}

#[tokio::test]
async fn bootstrap_repairs_blank_instance_client_id() {
    let pools = connect_migrate_and_bootstrap("sqlite::memory:")
        .await
        .unwrap();
    let key = crate::config_store::INSTANCE_CLIENT_ID_SETTING_KEY;
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let row = settings::Entity::find_by_id(key).one(tx).await?.unwrap();
                let mut am: settings::ActiveModel = row.into();
                am.value_text = Set("   ".to_string());
                am.update(tx).await
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();
    let repaired = settings::Entity::find_by_id(key)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(repaired.value_text.starts_with("marquee-auth-"));
}

#[tokio::test]
async fn bootstrap_preserves_revoked_moderator_permissions_across_restart() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("bootstrap_revoke_test.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = connect_migrate_and_bootstrap(&url).await.unwrap();

    let moderator = roles::Entity::find()
        .filter(roles::Column::Name.eq("Moderator"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("Moderator role seeded");

    pools
        .write_tx(|tx| {
            let role_id = moderator.id;
            Box::pin(async move {
                role_permissions::Entity::delete_many()
                    .filter(role_permissions::Column::RoleId.eq(role_id))
                    .filter(role_permissions::Column::Permission.eq("library.delete"))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();

    let still_absent = role_permissions::Entity::find()
        .filter(role_permissions::Column::RoleId.eq(moderator.id))
        .filter(role_permissions::Column::Permission.eq("library.delete"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .is_none();
    assert!(
        still_absent,
        "revoked Moderator permission must stay revoked"
    );
}

#[tokio::test]
async fn simple_profile_stage_groups_seeded_and_backfilled_with_rollup_recompute() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("bootstrap_stage_groups.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = connect_migrate_and_bootstrap(&url).await.unwrap();

    let watch_asap = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Name.eq("Watch ASAP (Movies)"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("seeded Watch ASAP profile");
    let seeded_items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(watch_asap.id))
        .all(pools.read().conn())
        .await
        .unwrap();
    let webdl_group = seeded_items
        .iter()
        .find(|i| i.quality_name == "WEBDL-1080p")
        .and_then(|i| i.group_name.as_deref());
    let webrip_group = seeded_items
        .iter()
        .find(|i| i.quality_name == "WEBRip-1080p")
        .and_then(|i| i.group_name.as_deref());
    assert_eq!(webdl_group, Some("WEB 1080p"));
    assert_eq!(webrip_group, Some("WEB 1080p"));

    let now = Utc::now().fixed_offset();
    let target_id = pools
        .write_tx(|tx| {
            let prof_id = watch_asap.id;
            Box::pin(async move {
                quality_profile_items::Entity::update_many()
                    .col_expr(
                        quality_profile_items::Column::GroupName,
                        sea_orm::sea_query::Expr::value(Option::<String>::None),
                    )
                    .filter(quality_profile_items::Column::QualityProfileId.eq(prof_id))
                    .exec(tx)
                    .await?;
                quality_profile_items::Entity::update_many()
                    .col_expr(
                        quality_profile_items::Column::Allowed,
                        sea_orm::sea_query::Expr::value(false),
                    )
                    .filter(quality_profile_items::Column::QualityProfileId.eq(prof_id))
                    .filter(quality_profile_items::Column::QualityName.eq("WEBRip-1080p"))
                    .exec(tx)
                    .await?;
                settings::Entity::delete_by_id("quality.simple_stage_groups_v2_backfilled")
                    .exec(tx)
                    .await?;

                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_quality_profile_id: Set(Some(prof_id)),
                    scan_quality_profile_mode: Set("library_default".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("WEBRip Backfill Test".to_string()),
                    sort_title: Set("webrip backfill test".to_string()),
                    year: Set(Some(2025)),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/movies/WEBRip Backfill Test (2025)".to_string()),
                    quality_profile_id: Set(Some(prof_id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    cutoff_met: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Movie.2025.1080p.WEBRip.x264-GRP.mkv".to_string()),
                    size_bytes: Set(3_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_source: Set(Some("WEBRip".to_string())),
                    quality_tier: Set(Some("WEBRip-1080p".to_string())),
                    custom_format_score: Set(Some(-10_000)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(vt.id)
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();

    let vt_after = version_targets::Entity::find_by_id(target_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(
        vt_after.cutoff_met,
        "1080p WEBRip target must meet 1080p WEB Simple cutoff after stage group backfill"
    );
}

#[tokio::test]
async fn series_rollup_backfill_heals_stale_future_episodes_cutoff_met() {
    let pools = connect_migrate_and_bootstrap("sqlite::memory:")
        .await
        .unwrap();

    let target_id = pools
        .write_tx(|tx| {
            Box::pin(async move {
                settings::Entity::delete_by_id("catalog.series_rollups_v2_backfilled")
                    .exec(tx)
                    .await?;

                let now = Utc::now().fixed_offset();
                let lib = libraries::ActiveModel {
                    name: Set("TV".to_string()),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/tv".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Landman".to_string()),
                    sort_title: Set("landman".to_string()),
                    year: Set(Some(2024)),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(1),
                    name: Set(Some("Season 1".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s2 = seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(2),
                    name: Set(Some("Season 2".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    air_date: Set(Some("2024-11-17".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(s2.id),
                    season_number: Set(2),
                    episode_number: Set(1),
                    air_date: Set(Some("2099-01-01".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/tv/Landman (2024)".to_string()),
                    quality_profile_id: Set(None),
                    monitored: Set(true),
                    monitor_preset: Set("future".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(1),
                    monitored_episode_count: Set(1),
                    available_episode_count: Set(0),
                    missing_monitored_count: Set(0),
                    cutoff_met: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Season 01/Landman.S01E01.1080p.WEB-DL.mkv".to_string()),
                    size_bytes: Set(2_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_source: Set(Some("WEBDL".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_file_episodes::ActiveModel {
                    media_file_id: Set(mf.id),
                    episode_id: Set(ep1.id),
                }
                .insert(tx)
                .await?;
                version_target_episodes::ActiveModel {
                    version_target_id: Set(vt.id),
                    episode_id: Set(ep1.id),
                    monitored: Set(false),
                    has_file: Set(true),
                    cutoff_met: Set(true),
                }
                .insert(tx)
                .await?;
                version_target_episodes::ActiveModel {
                    version_target_id: Set(vt.id),
                    episode_id: Set(ep2.id),
                    monitored: Set(true),
                    has_file: Set(false),
                    cutoff_met: Set(false),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(vt.id)
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();

    let vt_after = version_targets::Entity::find_by_id(target_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(
        vt_after.cutoff_met,
        "stale Future Episodes series target must heal to cutoff_met = true on startup backfill"
    );
}

#[tokio::test]
async fn bootstrap_defaults_idempotent_on_postgres_when_configured() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let pools = connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    assert_eq!(pools.engine(), marquee_db::DbEngine::Postgres);
    bootstrap_defaults(&pools)
        .await
        .expect("re-running bootstrap_defaults on postgres must be idempotent");
    assert_eq!(
        roles::Entity::find()
            .count(pools.read().conn())
            .await
            .unwrap(),
        5
    );
    let expected_scheduled = crate::jobs::ALL_JOB_SPECS
        .iter()
        .filter(|s| s.default_interval_secs.is_some())
        .count() as u64;
    let sched_count = job_schedules::Entity::find()
        .count(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(sched_count, expected_scheduled);
}

#[tokio::test]
async fn repair_simple_profile_stage_groups_skips_corrupted_json_without_clobbering_daily_fast_hd() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("corrupt_simple_cfg.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = connect_migrate_and_bootstrap(&url).await.unwrap();

    let daily_id: i64 = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let daily = quality_profiles::Entity::find()
                    .filter(quality_profiles::Column::Name.eq("TV — Daily & Broadcast"))
                    .one(tx)
                    .await?
                    .expect("seeded TV — Daily & Broadcast");
                let mut am: quality_profiles::ActiveModel = daily.clone().into();
                am.simple_config_json = Set(Some("{corrupted-json".to_string()));
                am.update(tx).await?;
                Ok::<_, sea_orm::DbErr>(daily.id)
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();

    let items = quality_profile_items::Entity::find()
        .filter(quality_profile_items::Column::QualityProfileId.eq(daily_id))
        .all(pools.read().conn())
        .await
        .unwrap();
    let web_1080 = items
        .iter()
        .find(|i| i.quality_name == "WEBDL-1080p")
        .expect("WEBDL-1080p item");
    assert_eq!(
        web_1080.group_name.as_deref(),
        Some("Fast HD"),
        "corrupted simple_config_json must skip repair instead of clobbering Fast HD group"
    );
}

#[tokio::test]
async fn starter_profiles_seed_and_backfill_default_labels_without_overwriting() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("default_labels_backfill.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = connect_migrate_and_bootstrap(&url).await.unwrap();
    seed_anime_profiles_if_needed(&pools).await.unwrap();

    let profiles = quality_profiles::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    let by_name: std::collections::HashMap<&str, Option<&str>> = profiles
        .iter()
        .map(|p| (p.name.as_str(), p.default_label.as_deref()))
        .collect();
    assert_eq!(by_name.get("Movies — 1080p").copied().flatten(), Some("1080p"));
    assert_eq!(by_name.get("Movies — 4K HDR").copied().flatten(), Some("4K HDR"));
    assert_eq!(
        by_name.get("Watch ASAP (Movies)").copied().flatten(),
        Some("Watch ASAP")
    );
    assert_eq!(
        by_name.get("TV — Weekly 1080p").copied().flatten(),
        Some("Weekly 1080p")
    );
    assert_eq!(
        by_name.get("TV — Daily & Broadcast").copied().flatten(),
        Some("Daily & Broadcast")
    );
    assert_eq!(
        by_name.get("Anime — Weekly Subbed").copied().flatten(),
        Some("Weekly Subbed")
    );
    assert_eq!(
        by_name.get("Anime — Archival / SeaDex Best").copied().flatten(),
        Some("Archival")
    );

    // Simulate legacy upgrade: remove backfill sentinel, clear one starter label, set a custom
    // label on another, and insert a custom Simple + Advanced profile with NULL default_label.
    let now = chrono::Utc::now().fixed_offset();
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                use marquee_db::entities::settings;
                settings::Entity::delete_by_id("quality.simple_default_labels_v1_backfilled")
                    .exec(tx)
                    .await?;
                let p_1080 = quality_profiles::Entity::find()
                    .filter(quality_profiles::Column::Name.eq("Movies — 1080p"))
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am: quality_profiles::ActiveModel = p_1080.into();
                am.default_label = Set(None);
                am.update(tx).await?;

                let p_4k = quality_profiles::Entity::find()
                    .filter(quality_profiles::Column::Name.eq("Movies — 4K HDR"))
                    .one(tx)
                    .await?
                    .unwrap();
                let mut am4k: quality_profiles::ActiveModel = p_4k.into();
                am4k.default_label = Set(Some("Theater 4K".to_string()));
                am4k.update(tx).await?;

                quality_profiles::ActiveModel {
                    name: Set("Anime — Custom Lab".to_string()),
                    default_label: Set(None),
                    media_type: Set("anime".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("custom".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                quality_profiles::ActiveModel {
                    name: Set("TRaSH UHD Bluray + WEB".to_string()),
                    default_label: Set(None),
                    media_type: Set("movie".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("Bluray-2160p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("trash".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                // Renamed seeded Simple profile retaining original external_id must derive from
                // the admin's new name rather than stamping the original preset's default_label.
                quality_profiles::ActiveModel {
                    name: Set("Movies — 4K Remux".to_string()),
                    default_label: Set(None),
                    media_type: Set("movie".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("Remux-2160p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("builtin".to_string()),
                    external_id: Set(Some("simple:movie_1080p".to_string())),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    bootstrap_defaults(&pools).await.unwrap();

    let after = quality_profiles::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    let after_map: std::collections::HashMap<&str, Option<&str>> = after
        .iter()
        .map(|p| (p.name.as_str(), p.default_label.as_deref()))
        .collect();
    assert_eq!(after_map.get("Movies — 1080p").copied().flatten(), Some("1080p"));
    assert_eq!(
        after_map.get("Movies — 4K HDR").copied().flatten(),
        Some("Theater 4K"),
        "existing non-null default_label must not be overwritten"
    );
    assert_eq!(
        after_map.get("Anime — Custom Lab").copied().flatten(),
        Some("Custom Lab")
    );
    assert_eq!(
        after_map.get("TRaSH UHD Bluray + WEB").copied().flatten(),
        None,
        "advanced profiles must not be backfilled"
    );
    assert_eq!(
        after_map.get("Movies — 4K Remux").copied().flatten(),
        Some("4K Remux"),
        "renamed seeded Simple profile must not inherit the original preset's default_label"
    );
}

#[tokio::test]
async fn seed_recommended_anime_profiles_reseeds_deleted_presets_when_marker_exists() {
    let pools = connect_migrate_and_bootstrap("sqlite::memory:")
        .await
        .unwrap();

    // First automatic seed populates all 4 Anime presets and sets KEY_ANIME_QUALITY_SEEDED.
    seed_anime_profiles_if_needed(&pools).await.unwrap();
    let count_anime = || async {
        quality_profiles::Entity::find()
            .filter(quality_profiles::Column::MediaType.eq("anime"))
            .count(pools.read().conn())
            .await
            .unwrap()
    };
    assert_eq!(count_anime().await, 4);

    // Simulate user deleting one preset earlier.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                quality_profiles::Entity::delete_many()
                    .filter(quality_profiles::Column::Name.eq("Anime — Weekly Subbed"))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();
    assert_eq!(count_anime().await, 3);

    // Automatic library-creation seed respects the one-time marker and does not re-add deleted presets.
    seed_anime_profiles_if_needed(&pools).await.unwrap();
    assert_eq!(count_anime().await, 3);

    // Explicit 1-click CTA (`seed_recommended_anime_profiles`) restores missing presets without duplicates.
    seed_recommended_anime_profiles(&pools).await.unwrap();
    assert_eq!(count_anime().await, 4);
}
