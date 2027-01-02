//! Migration down/up roundtrips, SQLite sequence preservation, and pool guardrails.

use chrono::Utc;
use marquee_db::entities::{libraries, media_items, roles, root_folders, version_targets};
use marquee_db::pools::DbPools;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, Set, Statement};
use sea_orm_migration::MigratorTrait;
use tempfile::TempDir;

use crate::common::open_sqlite_temp;
use crate::parity::assert_wave4_check_constraints_parity;

#[tokio::test]
async fn in_memory_sqlite_enforces_query_only_read_pool_and_redacts_pg_url_errors() {
    // 1. In-memory SQLite gets an isolated query_only=ON reader pool.
    let pools = DbPools::connect_and_migrate("sqlite::memory:")
        .await
        .expect("connect sqlite::memory:");
    let backend = pools.read().conn().get_database_backend();

    let ro_flag = pools
        .read()
        .conn()
        .query_one_raw(Statement::from_string(backend, "PRAGMA query_only;"))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<i64>(0)
        .unwrap();
    assert_eq!(ro_flag, 1, "SQLite ReadDb must enforce PRAGMA query_only=ON");

    let now = Utc::now().to_rfc3339();
    let ro_insert = pools
        .read()
        .conn()
        .execute_raw(Statement::from_string(
            backend,
            format!("INSERT INTO tags (name, created_at) VALUES ('mem-ro-guard', '{now}')"),
        ))
        .await;
    assert!(ro_insert.is_err(), "in-memory ReadDb must reject writes");

    let ro_temp = pools
        .read()
        .conn()
        .execute_raw(Statement::from_string(
            backend,
            "CREATE TEMP TABLE should_fail_temp (id INTEGER)",
        ))
        .await;
    assert!(
        ro_temp.is_err(),
        "PRAGMA query_only=ON must also block CREATE TEMP TABLE on ReadDb"
    );

    pools.health_check().await.expect("health_check checks reader and writer");
    pools.close_gracefully().await;

    // 2. Invalid PostgreSQL URL must redact credentials in the error chain.
    let secret = "SuperSecretPgPass_98765!";
    let bad_url = format!("postgres://admin:{secret}@:notaport/marquee");
    let err = match DbPools::connect_and_migrate(&bad_url).await {
        Ok(_) => panic!("malformed postgres URL must fail"),
        Err(e) => e,
    };
    let full_err = format!("{err:#}");
    assert!(
        !full_err.contains(secret),
        "PostgreSQL URL error must never leak plaintext password: {full_err}"
    );
}

#[tokio::test]
async fn migration_000004_enforces_hardened_constraints_unique_indexes_and_client_set_null() {
    use marquee_db::entities::{
        download_clients, media_aliases, remote_path_mappings, tracked_downloads,
    };

    let (_dir, pools) = open_sqlite_temp().await;
    let now = Utc::now().fixed_offset();

    // 1. tracked_downloads.client_id is nullable with ON DELETE SET NULL,
    //    active (client_id, external_id) is unique, and negative counters are rejected.
    let (dc_id, td_active_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let dc = download_clients::ActiveModel {
                    name: Set("qBit Test".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:8080".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some("hash-abc".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Movie.2025.1080p.mkv".to_string()),
                    size_bytes: Set(Some(1024)),
                    state: Set("downloading".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((dc.id, td.id))
            })
        })
        .await
        .unwrap();

    // Duplicate active (client_id, external_id) must fail uq_td_active_client_ext.
    let dup_active = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc_id)),
                    external_id: Set(Some("hash-abc".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Movie.2025.1080p.dup.mkv".to_string()),
                    state: Set("queued".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(
        dup_active.is_err(),
        "uq_td_active_client_ext must reject duplicate active tracked_downloads"
    );

    // Negative size_bytes must be rejected by CHECK constraint.
    let neg_size = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc_id)),
                    external_id: Set(Some("hash-neg".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Neg.Size.mkv".to_string()),
                    size_bytes: Set(Some(-1)),
                    state: Set("queued".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(neg_size.is_err(), "negative tracked_downloads.size_bytes must fail CHECK");

    // Mark active row imported -> deleting download_client succeeds and sets client_id = NULL.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let row = tracked_downloads::Entity::find_by_id(td_active_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut act: tracked_downloads::ActiveModel = row.into();
                act.state = Set("imported".to_string());
                act.update(tx).await?;
                download_clients::Entity::delete_by_id(dc_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("deleting client with terminal tracked download must SET NULL");

    let after_td = tracked_downloads::Entity::find_by_id(td_active_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("terminal tracked_download preserved");
    assert_eq!(after_td.client_id, None);

    // 2. Duplicate remote_path_mappings (host, remote_path) & media_aliases rejected.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                remote_path_mappings::ActiveModel {
                    host: Set("qbit".to_string()),
                    remote_path: Set("/downloads".to_string()),
                    local_path: Set("/mnt/downloads".to_string()),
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
    let dup_rpm = pools
        .write_tx(|tx| {
            Box::pin(async move {
                remote_path_mappings::ActiveModel {
                    host: Set("qbit".to_string()),
                    remote_path: Set("/downloads".to_string()),
                    local_path: Set("/mnt/other".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup_rpm.is_err(), "uq_remote_path_mappings_host_remote must reject duplicate");

    let item_id = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Alias Test".to_string()),
                    sort_title: Set("alias test".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_aliases::ActiveModel {
                    media_item_id: Set(item.id),
                    alias: Set("Alias One".to_string()),
                    normalized_alias: Set("alias one".to_string()),
                    source: Set("tmdb".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(item.id)
            })
        })
        .await
        .unwrap();
    let dup_alias = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_aliases::ActiveModel {
                    media_item_id: Set(item_id),
                    alias: Set("Alias One!".to_string()),
                    normalized_alias: Set("alias one".to_string()),
                    source: Set("tmdb".to_string()),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup_alias.is_err(), "uq_media_aliases_item_norm_src must reject duplicate");
}

#[tokio::test]
async fn migrations_000004_and_000003_down_and_up_roundtrip_preserves_sqlite_sequence() {
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        SqlxSqliteConnector,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("mig_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    // Boot via DbPools so all 4 migrations apply and seed defaults.
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    // Insert 2 libraries and delete the second so sqlite_sequence > MAX(id).
    let (kept_lib_id, deleted_lib_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let l1 = libraries::ActiveModel {
                    name: Set("Keep Best Match".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("best_match".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let l2 = libraries::ActiveModel {
                    name: Set("Temp Library".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("none".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                libraries::Entity::delete_by_id(l2.id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>((l1.id, l2.id))
            })
        })
        .await
        .unwrap();
    pools.close_gracefully().await;

    // Open single-connection writer directly and roll back migrations 000004 and 000003, then re-apply.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_000003 = (Migrator::migrations().len() - 2) as u32;
    Migrator::down(&conn, Some(steps_to_000003))
        .await
        .expect("down latest..=000003 must succeed cleanly");
    Migrator::up(&conn, None)
        .await
        .expect("re-up 000003..=latest must succeed cleanly");

    // Verify kept library survived (remapped from best_match -> none by 000003::down) and
    // inserting a new library gets an ID strictly greater than deleted_lib_id (sqlite_sequence preserved!).
    let kept = libraries::Entity::find_by_id(kept_lib_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("kept library present");
    assert_eq!(kept.scan_quality_profile_mode, "none");

    let new_lib = libraries::ActiveModel {
        name: Set("After Roundtrip".to_string()),
        media_type: Set("movie".to_string()),
        scan_quality_profile_mode: Set("best_match".to_string()),
        default_monitor_preset: Set("all".to_string()),
        default_minimum_availability: Set("released".to_string()),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&conn)
    .await
    .unwrap();
    assert!(
        new_lib.id > deleted_lib_id,
        "sqlite_sequence high-water mark must not recycle deleted library id {} (got {})",
        deleted_lib_id,
        new_lib.id
    );
}


#[tokio::test]
async fn migration_000007_sqlite_check_parity_and_down_up_roundtrip() {
    use marquee_db::entities::{
        indexers, media_files, pending_delayed_grabs, profile_sync_sources,
    };
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        SqlxSqliteConnector,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("mig_000007_parity.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    // Verify all 13 CHECK constraints are enforced immediately after fresh migration.
    assert_wave4_check_constraints_parity(&pools).await;

    // Insert valid rows utilizing columns added in migrations 000005 & 000006, plus child FK rows.
    let (pss_id, pdg_id, idx_id, mf_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Roundtrip 000007 Lib".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("best_match".to_string()),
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
                    path: Set("/media/roundtrip-000007".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Roundtrip Movie".to_string()),
                    sort_title: Set("roundtrip movie".to_string()),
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
                    folder_path: Set("Roundtrip Movie".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("Roundtrip.Movie.2026.mkv".to_string()),
                    size_bytes: Set(4_096),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let idx = indexers::ActiveModel {
                    name: Set("Roundtrip Indexer".to_string()),
                    protocol: Set("torznab".to_string()),
                    base_url: Set("https://idx.roundtrip.test".to_string()),
                    rate_limit_per_min: Set(30),
                    minimum_seeders: Set(2),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let pdg = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(item.id),
                    version_target_id: Set(vt.id),
                    indexer_id: Set(Some(idx.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Roundtrip.Movie.2026.1080p.mkv".to_string()),
                    download_url_enc: Set("enc:url".to_string()),
                    size_bytes: Set(Some(2_048)),
                    reason: Set("delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set(now),
                    state: Set("pending".to_string()),
                    retry_count: Set(3),
                    fallback_triggered: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let pss = profile_sync_sources::ActiveModel {
                    name: Set("TRaSH Movies".to_string()),
                    kind: Set("trash_guides".to_string()),
                    repo_url: Set("https://github.com/TRaSH-Guides/Guides".to_string()),
                    branch: Set("master".to_string()),
                    media_type: Set("movie".to_string()),
                    enabled: Set(true),
                    selected_profiles_json: Set(Some("[\"hd-bluray-web\"]".to_string())),
                    last_etag: Set(Some("W/\"etag-123\"".to_string())),
                    sync_policy: Set("merge_keep_custom".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((pss.id, pdg.id, idx.id, mf.id))
            })
        })
        .await
        .unwrap();
    pools.close_gracefully().await;

    // Roll back 000007 -> insert a legacy out-of-range value -> re-apply 000007 -> verify normalization & zero FK errors.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_000007 = (Migrator::migrations().len() - 6) as u32;
    Migrator::down(&conn, Some(steps_to_000007))
        .await
        .expect("latest..=000007::down must succeed cleanly with zero FK violations");

    // Pre-000007 SQLite allows a legacy invalid outbox_events.attempts = -5 and negative media_files.size_bytes.
    let now_str = Utc::now().to_rfc3339();
    conn.execute_raw(Statement::from_string(
        sea_orm::DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO outbox_events (topic, payload_json, state, attempts, next_attempt_at, created_at) \
             VALUES ('legacy.bad', '{{}}', 'pending', -5, '{now_str}', '{now_str}')"
        ),
    ))
    .await
    .expect("legacy pre-000007 negative attempts should insert when parity check is rolled back");

    Migrator::up(&conn, None)
        .await
        .expect("re-applying 000007::up must normalize legacy rows and pass PRAGMA foreign_key_check");

    // Verify legacy row was normalized to attempts = 0.
    let normalized_attempts = conn
        .query_one_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "SELECT attempts FROM outbox_events WHERE topic = 'legacy.bad'",
        ))
        .await
        .unwrap()
        .expect("legacy outbox row preserved")
        .try_get_by_index::<i32>(0)
        .unwrap();
    assert_eq!(normalized_attempts, 0);

    // Verify 000005 & 000006 columns survived the rebuild intact.
    let pss_after = profile_sync_sources::Entity::find_by_id(pss_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("profile_sync_source preserved");
    assert_eq!(
        pss_after.selected_profiles_json.as_deref(),
        Some("[\"hd-bluray-web\"]")
    );
    assert_eq!(pss_after.last_etag.as_deref(), Some("W/\"etag-123\""));
    assert_eq!(pss_after.sync_policy, "merge_keep_custom");

    let pdg_after = pending_delayed_grabs::Entity::find_by_id(pdg_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("pending_delayed_grab preserved");
    assert_eq!(pdg_after.retry_count, 3);
    assert!(pdg_after.fallback_triggered);
    assert_eq!(pdg_after.indexer_id, Some(idx_id));

    let mf_after = media_files::Entity::find_by_id(mf_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("media_file preserved");
    assert_eq!(mf_after.size_bytes, 4_096);

    // Verify PRAGMA foreign_key_check reports zero violations.
    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;",
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "expected zero FK violations after 000007 roundtrip");

    // Verify CHECK constraint is active again after re-up.
    let post_up_bad = conn
        .execute_raw(Statement::from_string(
            sea_orm::DatabaseBackend::Sqlite,
            format!(
                "INSERT INTO outbox_events (topic, payload_json, state, attempts, next_attempt_at, created_at) \
                 VALUES ('post.bad', '{{}}', 'pending', -1, '{now_str}', '{now_str}')"
            ),
        ))
        .await;
    assert!(
        post_up_bad.is_err(),
        "000007 CHECK constraint must reject negative attempts after re-applying migration"
    );
}


#[tokio::test]
async fn m0019_sidecar_boundaries_backfill_and_down_up_roundtrip() {
    use std::str::FromStr;

    use marquee_db::entities::{
        settings, user_identities, user_invites, user_request_quotas, user_watchlist_links,
        user_watchlist_preferences, users,
    };
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{ColumnTrait, DatabaseBackend, QueryFilter, SqlxSqliteConnector};
    use sea_orm_migration::MigratorTrait;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0019_backfill.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    // 1. Connect, apply all migrations, insert a fixture role, then close to open single writer for Migrator::down(2).
    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let role_id = pools
        .write_tx(|tx| {
            let now = Utc::now().fixed_offset();
            Box::pin(async move {
                let r = roles::ActiveModel {
                    name: Set("M0019TestRole".to_string()),
                    description: Set("m0019 migration fixture".to_string()),
                    is_system: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(r.id)
            })
        })
        .await
        .expect("insert fixture role");
    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    // 2. Roll back migrations down to 0019 so legacy pre-0019 schema is active.
    let steps_to_0019 = (Migrator::migrations().len() - 18) as u32;
    Migrator::down(&conn, Some(steps_to_0019))
        .await
        .expect("latest..=m0019::down must succeed cleanly");

    let now = Utc::now().fixed_offset();
    let now_str = Utc::now().to_rfc3339();
    let uid_quota = uuid::Uuid::new_v4().to_string();
    let uid_prefs_only = uuid::Uuid::new_v4().to_string();

    for (uid, uname) in [
        (&uid_quota, "m0019_user_quota"),
        (&uid_prefs_only, "m0019_user_prefs"),
    ] {
        users::ActiveModel {
            id: Set(uid.clone()),
            username: Set(uname.to_string()),
            email: Set(None),
            password_hash: Set(None),
            disabled: Set(false),
            preferences_json: Set("{}".to_string()),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&conn)
        .await
        .unwrap();
    }

    // 2a. Legacy MDBList credential stored in user_identities (+ Plex login identity that must stay untouched).
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO user_identities (user_id, provider, provider_subject, metadata_json, access_token_enc, token_updated_at, created_at, updated_at) \
             VALUES ('{uid_quota}', 'mdblist', 'mdb-777', '{{\"username\":\"legacy_mdb\",\"token_stale\":true}}', 'v2:enc-mdb', '{now_str}', '{now_str}', '{now_str}')"
        ),
    ))
    .await
    .expect("seed legacy mdblist identity");
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO user_identities (user_id, provider, provider_subject, metadata_json, access_token_enc, token_updated_at, created_at, updated_at) \
             VALUES ('{uid_quota}', 'plex', 'plex-555', '{{\"username\":\"plex_user\"}}', 'v2:enc-plex', '{now_str}', '{now_str}', '{now_str}')"
        ),
    ))
    .await
    .expect("seed plex login identity");

    // 2b. Legacy user_request_quotas rows: one with quota + movie auto-request, one pure prefs (all quotas NULL).
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO user_request_quotas (user_id, movie_limit, movie_window_days, tv_limit, tv_window_days, plex_auto_request_movies, plex_auto_request_tv, updated_at) \
             VALUES ('{uid_quota}', 5, 7, NULL, NULL, 1, 0, '{now_str}')"
        ),
    ))
    .await
    .expect("seed quota + prefs row");
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO user_request_quotas (user_id, movie_limit, movie_window_days, tv_limit, tv_window_days, plex_auto_request_movies, plex_auto_request_tv, updated_at) \
             VALUES ('{uid_prefs_only}', NULL, NULL, NULL, NULL, 0, 1, '{now_str}')"
        ),
    ))
    .await
    .expect("seed pure prefs row");

    // 2c. Legacy requests.settings containing plex_watchlist_sync_* keys.
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO settings (key, schema_version, value_text, encrypted, updated_at) \
             VALUES ('requests.settings', 1, '{{\"enabled\":true,\"movie_limit\":4,\"plex_watchlist_sync_enabled\":true,\"plex_watchlist_sync_interval_secs\":600}}', 0, '{now_str}') \
             ON CONFLICT(key) DO UPDATE SET value_text = excluded.value_text"
        ),
    ))
    .await
    .expect("seed legacy requests.settings");

    // 2d. Legacy user_invites row + dynamic settings key invite.target_plex.<id>.
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO user_invites (code_hash, code_enc, label, role_id, allow_local, allow_plex, profile_overrides_json, quota_override_json, plex_auto_request_movies, plex_auto_request_tv, max_uses, uses_count, created_at, updated_at) \
             VALUES ('hash-m0019', 'enc-code', 'Legacy Plex Invite', {role_id}, 0, 1, '[]', '{{}}', 0, 0, 1, 0, '{now_str}', '{now_str}')"
        ),
    ))
    .await
    .expect("seed legacy invite");
    let invite_id: i64 = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT id FROM user_invites WHERE code_hash = 'hash-m0019'".to_string(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    conn.execute_raw(Statement::from_string(
        DatabaseBackend::Sqlite,
        format!(
            "INSERT INTO settings (key, schema_version, value_text, encrypted, updated_at) \
             VALUES ('invite.target_plex.{invite_id}', 1, '{{\"plex_id\":\"999123\",\"username\":\"plex_friend\",\"email\":\"friend@plex.test\"}}', 0, '{now_str}')"
        ),
    ))
    .await
    .expect("seed legacy invite.target_plex setting");

    // 3. Apply migration 0019::up and verify ALL 4 backfills + cleanups!
    Migrator::up(&conn, Some(1))
        .await
        .expect("m0019::up must migrate all legacy rows cleanly");

    // 3a. MDBList migrated to user_watchlist_links; deleted from user_identities; Plex identity untouched.
    let mdb_link = user_watchlist_links::Entity::find()
        .filter(user_watchlist_links::Column::UserId.eq(&uid_quota))
        .filter(user_watchlist_links::Column::Provider.eq("mdblist"))
        .one(&conn)
        .await
        .unwrap()
        .expect("mdblist row migrated to user_watchlist_links");
    assert_eq!(mdb_link.external_subject, "mdb-777");
    assert_eq!(mdb_link.external_username.as_deref(), Some("legacy_mdb"));
    assert_eq!(mdb_link.api_key_enc, "v2:enc-mdb");
    assert!(mdb_link.token_stale);

    let remaining_identities = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(&uid_quota))
        .all(&conn)
        .await
        .unwrap();
    assert_eq!(remaining_identities.len(), 1);
    assert_eq!(remaining_identities[0].provider, "plex");

    // 3b. Both users migrated to user_watchlist_preferences; pure-prefs row pruned from user_request_quotas.
    let pref1 = user_watchlist_preferences::Entity::find_by_id(uid_quota.clone())
        .one(&conn)
        .await
        .unwrap()
        .expect("quota user prefs migrated");
    assert!(pref1.plex_auto_request_movies);
    assert!(!pref1.plex_auto_request_tv);
    let pref2 = user_watchlist_preferences::Entity::find_by_id(uid_prefs_only.clone())
        .one(&conn)
        .await
        .unwrap()
        .expect("pure prefs user migrated");
    assert!(!pref2.plex_auto_request_movies);
    assert!(pref2.plex_auto_request_tv);

    assert!(
        user_request_quotas::Entity::find_by_id(uid_quota.clone())
            .one(&conn)
            .await
            .unwrap()
            .is_some(),
        "user with real quota overrides must remain in user_request_quotas"
    );
    assert!(
        user_request_quotas::Entity::find_by_id(uid_prefs_only.clone())
            .one(&conn)
            .await
            .unwrap()
            .is_none(),
        "pure-prefs row with all NULL quotas must be pruned from user_request_quotas"
    );

    // 3c. watchlist.settings created with plex_watchlist_sync_* and stripped from requests.settings.
    let wl_setting = settings::Entity::find_by_id("watchlist.settings")
        .one(&conn)
        .await
        .unwrap()
        .expect("watchlist.settings created");
    let wl_json: serde_json::Value = serde_json::from_str(&wl_setting.value_text).unwrap();
    assert_eq!(wl_json["plex_watchlist_sync_enabled"], true);
    assert_eq!(wl_json["plex_watchlist_sync_interval_secs"], 600);

    let req_setting = settings::Entity::find_by_id("requests.settings")
        .one(&conn)
        .await
        .unwrap()
        .expect("requests.settings preserved");
    let req_json: serde_json::Value = serde_json::from_str(&req_setting.value_text).unwrap();
    assert_eq!(req_json["movie_limit"], 4);
    assert!(req_json.get("plex_watchlist_sync_enabled").is_none());
    assert!(req_json.get("plex_watchlist_sync_interval_secs").is_none());

    // 3d. invite.target_plex.<id> promoted to user_invites columns and deleted from settings.
    let migrated_inv = user_invites::Entity::find_by_id(invite_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("invite present");
    assert_eq!(migrated_inv.target_plex_id.as_deref(), Some("999123"));
    assert_eq!(
        migrated_inv.target_plex_username.as_deref(),
        Some("plex_friend")
    );
    assert_eq!(
        migrated_inv.target_plex_email.as_deref(),
        Some("friend@plex.test")
    );
    assert!(
        settings::Entity::find_by_id(format!("invite.target_plex.{invite_id}"))
            .one(&conn)
            .await
            .unwrap()
            .is_none(),
        "dynamic invite.target_plex setting key must be deleted"
    );

    // 4. Roll back m0019::down and verify reverse migration restores legacy layout, then re-apply up!
    Migrator::down(&conn, Some(1))
        .await
        .expect("second m0019::down must cleanly reverse-migrate data");

    let restored_mdb = user_identities::Entity::find()
        .filter(user_identities::Column::UserId.eq(&uid_quota))
        .filter(user_identities::Column::Provider.eq("mdblist"))
        .one(&conn)
        .await
        .unwrap()
        .expect("m0019::down restores mdblist into user_identities");
    assert_eq!(restored_mdb.provider_subject, "mdb-777");
    assert_eq!(restored_mdb.access_token_enc.as_deref(), Some("v2:enc-mdb"));

    let restored_invite_setting =
        settings::Entity::find_by_id(format!("invite.target_plex.{invite_id}"))
            .one(&conn)
            .await
            .unwrap()
            .expect("m0019::down restores invite.target_plex.<id> setting");
    assert!(restored_invite_setting.value_text.contains("999123"));

    Migrator::up(&conn, None)
        .await
        .expect("re-applying m0019::up after rollback must succeed cleanly");
    assert!(
        user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(&uid_quota))
            .filter(user_watchlist_links::Column::Provider.eq("mdblist"))
            .one(&conn)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn m0020_media_server_silo_check_and_machine_id_roundtrip() {
    use std::str::FromStr;

    use marquee_db::entities::media_servers;
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{DatabaseBackend, SqlxSqliteConnector};
    use sea_orm_migration::MigratorTrait;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0020_silo.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    // 1. Inserting a Silo media server with machine_id succeeds.
    let silo = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_servers::ActiveModel {
                    name: Set("Home Silo".to_string()),
                    server_type: Set("silo".to_string()),
                    base_url: Set("http://127.0.0.1:8090".to_string()),
                    machine_id: Set(Some("silo-node-01".to_string())),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .expect("insert silo media server");
    assert_eq!(silo.server_type, "silo");
    assert_eq!(silo.machine_id.as_deref(), Some("silo-node-01"));

    // 2. Inserting a Plex server alongside Silo persists across rollback.
    let plex = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_servers::ActiveModel {
                    name: Set("Home Plex".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32400".to_string()),
                    machine_id: Set(Some("plex-machine-99".to_string())),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .expect("insert plex media server");

    // 3. Invalid server_type is still rejected by CHECK constraint.
    let bad = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_servers::ActiveModel {
                    name: Set("Bad Server".to_string()),
                    server_type: Set("kodi".to_string()),
                    base_url: Set("http://127.0.0.1:8080".to_string()),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad.is_err(), "CHECK constraint must reject unknown server_type");

    // 4. UNIQUE(name) constraint must remain intact after SQLite rebuild.
    let dup_name = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_servers::ActiveModel {
                    name: Set("Home Plex".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32401".to_string()),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup_name.is_err(), "UNIQUE(name) constraint must survive SQLite rebuild");

    pools.close_gracefully().await;

    // 5. Rollback m0020::down removes silo rows & drops machine_id while keeping Plex; re-up restores silo support.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0020 = (Migrator::migrations().len() - 19) as u32;
    Migrator::down(&conn, Some(steps_to_0020))
        .await
        .expect("latest..=m0020::down must succeed cleanly");
    let remaining: i64 = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("SELECT COUNT(*) FROM media_servers WHERE id = {}", plex.id),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    assert_eq!(remaining, 1, "existing Plex server must survive m0020::down");

    Migrator::up(&conn, None)
        .await
        .expect("m0020+m0021::up re-apply must succeed cleanly");
}

#[tokio::test]
async fn m0021_trakt_support_check_and_rollback_roundtrip() {
    use std::str::FromStr;

    use marquee_db::entities::{
        import_lists, media_requests, quality_profiles, user_watchlist_items, user_watchlist_links,
        users,
    };
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{DatabaseBackend, SqlxSqliteConnector};
    use sea_orm_migration::MigratorTrait;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0021_trakt.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();
    let uid = uuid::Uuid::new_v4().to_string();

    let profile_id = pools
        .write_tx(|tx| {
            let uid = uid.clone();
            Box::pin(async move {
                users::ActiveModel {
                    id: Set(uid),
                    username: Set("trakt_test_user".to_string()),
                    password_hash: Set(Some("hash".to_string())),
                    disabled: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let qp = quality_profiles::ActiveModel {
                    name: Set("Trakt Test Profile".to_string()),
                    media_type: Set("movie".to_string()),
                    mode: Set("simple".to_string()),
                    cutoff_quality: Set("webdl_1080p".to_string()),
                    upgrade_allowed: Set(true),
                    min_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(qp.id)
            })
        })
        .await
        .expect("seed user and quality profile");

    // 1. Inserting Trakt import list, Trakt watchlist item, and Trakt watchlist request succeeds.
    pools
        .write_tx(|tx| {
            let uid = uid.clone();
            Box::pin(async move {
                import_lists::ActiveModel {
                    name: Set("Trakt Trending".to_string()),
                    provider: Set("trakt".to_string()),
                    enabled: Set(true),
                    action: Set("browse_only".to_string()),
                    media_filter: Set("all".to_string()),
                    config_json: Set(r#"{"list_kind":"chart","chart":"trending"}"#.to_string()),
                    show_on_discover: Set(true),
                    discover_sort_order: Set(100),
                    monitored: Set(true),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(50),
                    sync_interval_minutes: Set(720),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_watchlist_items::ActiveModel {
                    user_id: Set(uid.clone()),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(603),
                    title: Set("The Matrix".to_string()),
                    source: Set("trakt".to_string()),
                    added_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_watchlist_links::ActiveModel {
                    user_id: Set(uid.clone()),
                    provider: Set("trakt".to_string()),
                    external_subject: Set("trakt-user-slug".to_string()),
                    external_username: Set(Some("trakt_user".to_string())),
                    api_key_enc: Set("v2:enc-trakt".to_string()),
                    auto_request_enabled: Set(false),
                    token_stale: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_requests::ActiveModel {
                    user_id: Set(uid),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(603),
                    title: Set("The Matrix".to_string()),
                    quality_profile_id: Set(profile_id),
                    status: Set("pending".to_string()),
                    source: Set("trakt_watchlist".to_string()),
                    monitor_future_seasons: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .expect("insert Trakt rows");

    // 2. Verify idx_media_requests_target exists after SQLite rebuild.
    let idx_count: i64 = pools
        .read()
        .conn()
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_media_requests_target'".to_string(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    assert_eq!(idx_count, 1, "idx_media_requests_target must exist after m0021");

    pools.close_gracefully().await;

    // 3. Rollback m0021::down cleans up Trakt rows and narrows constraints cleanly; re-up succeeds.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0021 = (Migrator::migrations().len() - 20) as u32;
    Migrator::down(&conn, Some(steps_to_0021))
        .await
        .expect("latest..=m0021::down must succeed cleanly");
    Migrator::up(&conn, None)
        .await
        .expect("m0021..=latest::up re-apply must succeed cleanly");
}

#[tokio::test]
async fn m0022_notification_apprise_and_script_check_and_rollback_roundtrip() {
    use std::str::FromStr;

    use marquee_db::entities::notification_channels;
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{DatabaseBackend, SqlxSqliteConnector};
    use sea_orm_migration::MigratorTrait;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0022_notifications.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    // 1. Inserting Apprise, CustomScript, and existing Discord rows succeeds.
    let (apprise, script, discord) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let apprise = notification_channels::ActiveModel {
                    name: Set("Homelab Apprise".to_string()),
                    channel_type: Set("apprise".to_string()),
                    config_json: Set(r#"{"url":"http://apprise:8000"}"#.to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let script = notification_channels::ActiveModel {
                    name: Set("Post-Import Script".to_string()),
                    channel_type: Set("custom_script".to_string()),
                    config_json: Set(r#"{"script_path":"/usr/local/bin/notify.sh"}"#.to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let discord = notification_channels::ActiveModel {
                    name: Set("Discord Alerts".to_string()),
                    channel_type: Set("discord".to_string()),
                    config_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((apprise, script, discord))
            })
        })
        .await
        .expect("insert apprise, custom_script, and discord channels");
    assert_eq!(apprise.channel_type, "apprise");
    assert_eq!(script.channel_type, "custom_script");

    // 2. Unknown channel_type is rejected by CHECK constraint.
    let bad = pools
        .write_tx(|tx| {
            Box::pin(async move {
                notification_channels::ActiveModel {
                    name: Set("Bad Provider".to_string()),
                    channel_type: Set("carrier_pigeon".to_string()),
                    config_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad.is_err(), "CHECK constraint must reject unknown channel_type");

    // 3. UNIQUE(name) constraint must survive SQLite table rebuild.
    let dup = pools
        .write_tx(|tx| {
            Box::pin(async move {
                notification_channels::ActiveModel {
                    name: Set("Discord Alerts".to_string()),
                    channel_type: Set("webhook".to_string()),
                    config_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup.is_err(), "UNIQUE(name) must remain enforced after m0022 rebuild");

    pools.close_gracefully().await;

    // 4. Rollback m0022::down removes apprise & custom_script while keeping discord, then re-up succeeds.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0022 = (Migrator::migrations().len() - 21) as u32;
    Migrator::down(&conn, Some(steps_to_0022))
        .await
        .expect("latest..=m0022::down must succeed cleanly");

    let discord_remaining: i64 = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!("SELECT COUNT(*) FROM notification_channels WHERE id = {}", discord.id),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    assert_eq!(discord_remaining, 1, "existing discord channel must survive m0022::down");

    Migrator::up(&conn, None)
        .await
        .expect("m0022::up re-apply must succeed cleanly");
}

#[tokio::test]
async fn m0024_import_lists_expansion_check_and_rollback_roundtrip() {
    use std::str::FromStr;

    use marquee_db::entities::{import_list_items, import_list_tags, import_lists, tags};
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{DatabaseBackend, SqlxSqliteConnector};
    use sea_orm_migration::MigratorTrait;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0024_import_lists.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    // 1. Inserting all 7 supported providers (2 existing + 5 expanded) plus child items/tags succeeds.
    let (mdblist_id, tmdb_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let tag = tags::ActiveModel {
                    name: Set("m0024-tag".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let mut mdb_id = 0i64;
                let mut first_tmdb_id = 0i64;
                for (name, provider, cfg) in [
                    ("Existing MDBList", "mdblist", r#"{"list_id":10}"#),
                    ("Existing Trakt", "trakt", r#"{"list_kind":"chart","chart":"trending"}"#),
                    ("TMDB Popular", "tmdb", r#"{"list_kind":"popular"}"#),
                    ("Plex Watchlist", "plex", r#"{"mode":"token"}"#),
                    ("Letterboxd Feed", "letterboxd", r#"{"username":"cinephile"}"#),
                    ("Custom JSON", "custom_json", r#"{"url":"https://lists.example/movies.json"}"#),
                    ("Custom RSS", "custom_rss", r#"{"url":"https://lists.example/feed.xml"}"#),
                ] {
                    let row = import_lists::ActiveModel {
                        name: Set(name.to_string()),
                        provider: Set(provider.to_string()),
                        enabled: Set(true),
                        action: Set("browse_only".to_string()),
                        media_filter: Set("all".to_string()),
                        config_json: Set(cfg.to_string()),
                        show_on_discover: Set(true),
                        discover_sort_order: Set(100),
                        monitored: Set(true),
                        search_on_add: Set(false),
                        max_items_per_sync: Set(50),
                        sync_interval_minutes: Set(720),
                        last_item_count: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    if provider == "mdblist" {
                        mdb_id = row.id;
                    }
                    if provider == "tmdb" {
                        first_tmdb_id = row.id;
                        import_list_items::ActiveModel {
                            import_list_id: Set(row.id),
                            rank: Set(1),
                            media_type: Set("movie".to_string()),
                            tmdb_id: Set(603),
                            title: Set("The Matrix".to_string()),
                            synced_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        import_list_tags::ActiveModel {
                            import_list_id: Set(row.id),
                            tag_id: Set(tag.id),
                        }
                        .insert(tx)
                        .await?;
                    }
                }
                Ok::<_, sea_orm::DbErr>((mdb_id, first_tmdb_id))
            })
        })
        .await
        .expect("insert all 7 import list providers");
    assert!(mdblist_id > 0 && tmdb_id > 0);

    // 2. Unknown provider is rejected by CHECK constraint.
    let bad = pools
        .write_tx(|tx| {
            Box::pin(async move {
                import_lists::ActiveModel {
                    name: Set("Disallowed Scraper".to_string()),
                    provider: Set("imdb_scraper".to_string()),
                    enabled: Set(true),
                    action: Set("browse_only".to_string()),
                    media_filter: Set("all".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(false),
                    discover_sort_order: Set(100),
                    monitored: Set(true),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(50),
                    sync_interval_minutes: Set(720),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad.is_err(), "CHECK constraint must reject unknown import_lists.provider");

    pools.close_gracefully().await;

    // 3. Rollback m0024::down removes the 5 new providers (and child rows) while preserving mdblist/trakt; re-up restores support.
    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0024 = (Migrator::migrations().len() - 23) as u32;
    Migrator::down(&conn, Some(steps_to_0024))
        .await
        .expect("latest..=m0024::down must succeed cleanly");

    let surviving_count: i64 = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM import_lists".to_string(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    assert_eq!(surviving_count, 2, "only mdblist and trakt rows should remain after m0024::down");

    let post_down_tmdb = conn
        .execute_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            format!(
                "INSERT INTO import_lists (name, provider, enabled, action, media_filter, config_json, show_on_discover, discover_sort_order, monitored, search_on_add, max_items_per_sync, sync_interval_minutes, last_item_count, created_at, updated_at) VALUES ('Should Fail After Down', 'tmdb', 1, 'browse_only', 'all', '{{}}', 0, 100, 1, 0, 50, 720, 0, '{now}', '{now}')"
            ),
        ))
        .await;
    assert!(
        post_down_tmdb.is_err(),
        "m0024::down must narrow CHECK constraint back to ('mdblist', 'trakt')"
    );

    Migrator::up(&conn, None)
        .await
        .expect("m0024::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "expected zero FK violations after m0024 roundtrip");

    // Inserting a new provider after re-up succeeds again.
    import_lists::ActiveModel {
        name: Set("Post Re-Up Letterboxd".to_string()),
        provider: Set("letterboxd".to_string()),
        enabled: Set(true),
        action: Set("browse_only".to_string()),
        media_filter: Set("all".to_string()),
        config_json: Set(r#"{"username":"dave"}"#.to_string()),
        show_on_discover: Set(false),
        discover_sort_order: Set(100),
        shared_with_users: Set(false),
        monitored: Set(true),
        search_on_add: Set(false),
        max_items_per_sync: Set(50),
        sync_interval_minutes: Set(720),
        last_item_count: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&conn)
    .await
    .expect("m0024 re-up restores expanded provider CHECK constraint");
}

#[tokio::test]
async fn m0025_import_lists_oauth_providers_check_and_rollback_roundtrip() {
    use marquee_db::entities::import_lists;
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        DatabaseBackend, SqlxSqliteConnector, Statement,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("mig_000025_oauth_providers.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    pools
        .write_tx(|tx| {
            Box::pin(async move {
                for provider in ["tmdb", "simkl", "anilist", "myanimelist"] {
                    import_lists::ActiveModel {
                        name: Set(format!("List {provider}")),
                        provider: Set(provider.to_string()),
                        enabled: Set(true),
                        action: Set("browse_only".to_string()),
                        media_filter: Set("all".to_string()),
                        config_json: Set("{}".to_string()),
                        show_on_discover: Set(false),
                        discover_sort_order: Set(100),
                        monitored: Set(true),
                        search_on_add: Set(false),
                        max_items_per_sync: Set(50),
                        sync_interval_minutes: Set(720),
                        last_item_count: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("insert tmdb + simkl + anilist + myanimelist rows");
    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0025 = (Migrator::migrations().len() - 24) as u32;
    Migrator::down(&conn, Some(steps_to_0025))
        .await
        .expect("latest..=m0025::down must succeed cleanly");

    let surviving: i64 = conn
        .query_one_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT COUNT(*) FROM import_lists".to_string(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index(0)
        .unwrap();
    assert_eq!(surviving, 1, "only tmdb row should survive m0025::down");

    let post_down_simkl = import_lists::ActiveModel {
        name: Set("Should Fail After m0025 Down".to_string()),
        provider: Set("simkl".to_string()),
        enabled: Set(true),
        action: Set("browse_only".to_string()),
        media_filter: Set("all".to_string()),
        config_json: Set("{}".to_string()),
        show_on_discover: Set(false),
        discover_sort_order: Set(100),
        monitored: Set(true),
        search_on_add: Set(false),
        max_items_per_sync: Set(50),
        sync_interval_minutes: Set(720),
        last_item_count: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
        ..Default::default()
    }
    .insert(&conn)
    .await;
    assert!(post_down_simkl.is_err());

    Migrator::up(&conn, None)
        .await
        .expect("m0025::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "zero FK violations after m0025 roundtrip");
}

#[tokio::test]
async fn migration_000026_multi_user_import_lists_roundtrip_and_cascade() {
    use marquee_db::entities::{import_lists, user_import_list_preferences, users};
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        DatabaseBackend, SqlxSqliteConnector, Statement,
        sea_query::OnConflict,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("m0026_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let (user_id, list_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let uid = "00000000-0000-0000-0000-000000000099".to_string();
                users::ActiveModel {
                    id: Set(uid.clone()),
                    username: Set("listowner".to_string()),
                    email: Set(Some("owner@example.test".to_string())),
                    password_hash: Set(None),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                let personal = import_lists::ActiveModel {
                    name: Set("Personal List".to_string()),
                    provider: Set("tmdb".to_string()),
                    enabled: Set(true),
                    action: Set("browse_only".to_string()),
                    media_filter: Set("all".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(true),
                    discover_sort_order: Set(100),
                    owner_user_id: Set(Some(uid.clone())),
                    shared_with_users: Set(false),
                    monitored: Set(false),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(50),
                    sync_interval_minutes: Set(720),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let global = import_lists::ActiveModel {
                    name: Set("Global List".to_string()),
                    provider: Set("tmdb".to_string()),
                    enabled: Set(true),
                    action: Set("browse_only".to_string()),
                    media_filter: Set("all".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(true),
                    discover_sort_order: Set(50),
                    owner_user_id: Set(None),
                    shared_with_users: Set(true),
                    monitored: Set(false),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(50),
                    sync_interval_minutes: Set(720),
                    last_item_count: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                // Upsert user preference twice to verify dual-DB OnConflict semantics.
                user_import_list_preferences::Entity::insert(
                    user_import_list_preferences::ActiveModel {
                        user_id: Set(uid.clone()),
                        import_list_id: Set(global.id),
                        hidden: Set(true),
                        updated_at: Set(now),
                    },
                )
                .on_conflict(
                    OnConflict::columns([
                        user_import_list_preferences::Column::UserId,
                        user_import_list_preferences::Column::ImportListId,
                    ])
                    .update_columns([
                        user_import_list_preferences::Column::Hidden,
                        user_import_list_preferences::Column::UpdatedAt,
                    ])
                    .to_owned(),
                )
                .exec(tx)
                .await?;
                assert!(personal.id > 0);
                Ok::<_, sea_orm::DbErr>((uid, global.id))
            })
        })
        .await
        .expect("seed personal/global lists and pref");

    // Verify ON DELETE CASCADE removes both personal list and user preference when user is deleted.
    pools
        .write_tx(|tx| {
            let uid = user_id.clone();
            Box::pin(async move {
                users::Entity::delete_by_id(uid).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete user cascades");
    let remaining_lists = import_lists::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(remaining_lists.len(), 1);
    assert_eq!(remaining_lists[0].id, list_id);
    assert!(
        user_import_list_preferences::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap()
            .is_empty()
    );
    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_0026 = (Migrator::migrations().len() - 25) as u32;
    Migrator::down(&conn, Some(steps_to_0026))
        .await
        .expect("latest..=m0026::down must succeed cleanly");
    Migrator::up(&conn, None)
        .await
        .expect("m0026::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "zero FK violations after m0026 roundtrip");
}

#[tokio::test]
async fn migration_000027_sonarr_radarr_parity_phase0_roundtrip_and_constraints() {
    use marquee_db::entities::{
        delay_profiles, import_exclusions, media_server_tags, media_servers,
        notification_channel_tags, notification_channels, release_profiles, tags,
    };
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        DatabaseBackend, SqlxSqliteConnector, Statement,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("m0027_phase0.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    // 1. TVDB-only import exclusion succeeds, while (NULL, NULL) is rejected by CHECK.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                import_exclusions::ActiveModel {
                    media_type: Set("series".to_string()),
                    tmdb_id: Set(None),
                    tvdb_id: Set(Some(81189)),
                    title: Set("Breaking Bad".to_string()),
                    year: Set(Some(2008)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("tvdb-only exclusion inserts cleanly");

    crate::common::assert_rejected_sql(
        &pools,
        "INSERT INTO import_exclusions (media_type, tmdb_id, tvdb_id, title, created_at) VALUES ('series', NULL, NULL, 'Invalid', '2026-01-01T00:00:00Z')",
        "import_exclusions with both tmdb_id and tvdb_id NULL",
    )
    .await;
    crate::common::assert_rejected_sql(
        &pools,
        "INSERT INTO import_exclusions (media_type, tmdb_id, tvdb_id, title, created_at) VALUES ('series', NULL, 81189, 'Duplicate TVDB', '2026-01-01T00:00:00Z')",
        "duplicate (media_type, tvdb_id) partial unique index",
    )
    .await;

    // 2. Per-media_type default delay profiles allowed, duplicate same media_type default rejected.
    let (tag_id, chan_id, srv_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                delay_profiles::ActiveModel {
                    name: Set("Default Any".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    is_default: Set(true),
                    enable_usenet: Set(true),
                    enable_torrent: Set(true),
                    media_type: Set("any".to_string()),
                    preferred_protocol: Set("usenet".to_string()),
                    usenet_delay_mins: Set(0),
                    torrent_delay_mins: Set(0),
                    fallback_protocol_delay_mins: Set(0),
                    min_usenet_age_mins: Set(0),
                    bypass_if_highest_quality: Set(true),
                    bypass_if_above_cf_score: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                delay_profiles::ActiveModel {
                    name: Set("Default TV Usenet Only".to_string()),
                    priority: Set(5),
                    enabled: Set(true),
                    is_default: Set(true),
                    enable_usenet: Set(true),
                    enable_torrent: Set(false),
                    media_type: Set("series".to_string()),
                    preferred_protocol: Set("usenet".to_string()),
                    usenet_delay_mins: Set(180),
                    torrent_delay_mins: Set(0),
                    fallback_protocol_delay_mins: Set(0),
                    min_usenet_age_mins: Set(0),
                    bypass_if_highest_quality: Set(true),
                    bypass_if_above_cf_score: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                release_profiles::ActiveModel {
                    name: Set("TV Only RP".to_string()),
                    enabled: Set(true),
                    media_type: Set("series".to_string()),
                    required_json: Set("[]".to_string()),
                    ignored_json: Set("[]".to_string()),
                    indexer_id: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let tag = tags::ActiveModel {
                    name: Set("4k".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let chan = notification_channels::ActiveModel {
                    name: Set("Discord 4K".to_string()),
                    channel_type: Set("discord".to_string()),
                    config_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let srv = media_servers::ActiveModel {
                    name: Set("Plex Main".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://localhost:32400".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                notification_channel_tags::ActiveModel {
                    channel_id: Set(chan.id),
                    tag_id: Set(tag.id),
                }
                .insert(tx)
                .await?;
                media_server_tags::ActiveModel {
                    media_server_id: Set(srv.id),
                    tag_id: Set(tag.id),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((tag.id, chan.id, srv.id))
            })
        })
        .await
        .expect("insert phase 0 entities");
    assert!(chan_id > 0 && srv_id > 0);

    // Deleting tag cascades cleanly to both new tag join tables.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                tags::Entity::delete_by_id(tag_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete tag cascades");
    assert!(
        notification_channel_tags::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        media_server_tags::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap()
            .is_empty()
    );

    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_m0027 = (Migrator::migrations().len() - 26) as u32;
    Migrator::down(&conn, Some(steps_to_m0027))
        .await
        .expect("m0027::down must succeed cleanly");
    Migrator::up(&conn, None)
        .await
        .expect("m0027::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "zero FK violations after m0027 roundtrip");
}

#[tokio::test]
async fn migration_000028_sonarr_radarr_parity_track_a_roundtrip_and_constraints() {
    use marquee_db::entities::{import_list_managed_targets, import_lists, quality_definitions};
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{DatabaseBackend, QueryFilter, ColumnTrait, sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions}};
    use sea_orm::SqlxSqliteConnector;
    use std::str::FromStr;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("m0028_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    // 1. quality_definitions allows same quality_name across 'movie' and 'series',
    //    rejects duplicate (media_type, quality_name), invalid media_type, and max < min.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                quality_definitions::ActiveModel {
                    media_type: Set("movie".to_string()),
                    quality_name: Set("WEBDL-1080p".to_string()),
                    title: Set("Movie 1080p".to_string()),
                    min_mb_per_min: Set(10.0),
                    max_mb_per_min: Set(Some(100.0)),
                    preferred_mb_per_min: Set(Some(50.0)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                quality_definitions::ActiveModel {
                    media_type: Set("series".to_string()),
                    quality_name: Set("WEBDL-1080p".to_string()),
                    title: Set("Series 1080p".to_string()),
                    min_mb_per_min: Set(5.0),
                    max_mb_per_min: Set(Some(80.0)),
                    preferred_mb_per_min: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("same quality_name for movie and series must succeed");

    let dup_err = pools
        .write_tx(|tx| {
            Box::pin(async move {
                quality_definitions::ActiveModel {
                    media_type: Set("movie".to_string()),
                    quality_name: Set("WEBDL-1080p".to_string()),
                    title: Set("Dup".to_string()),
                    min_mb_per_min: Set(1.0),
                    max_mb_per_min: Set(None),
                    preferred_mb_per_min: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup_err.is_err(), "duplicate (media_type, quality_name) must fail");

    let bad_mt = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tx.execute_unprepared(
                    "INSERT INTO quality_definitions (media_type, quality_name, title, min_mb_per_min) \
                     VALUES ('podcast', 'Audio', 'Audio', 1.0);",
                )
                .await
            })
        })
        .await;
    assert!(bad_mt.is_err(), "invalid quality_definitions.media_type must fail CHECK");

    let bad_bounds = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tx.execute_unprepared(
                    "INSERT INTO quality_definitions (media_type, quality_name, title, min_mb_per_min, max_mb_per_min) \
                     VALUES ('movie', 'BadBounds', 'Bad', 50.0, 10.0);",
                )
                .await
            })
        })
        .await;
    assert!(bad_bounds.is_err(), "max_mb_per_min < min_mb_per_min must fail CHECK");

    // 2. import_lists.sync_level CHECK + import_list_managed_targets PK & ON DELETE CASCADE.
    let bad_sync = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tx.execute_unprepared(&format!(
                    "INSERT INTO import_lists (name, provider, enabled, action, media_filter, config_json, \
                     show_on_discover, discover_sort_order, monitored, search_on_add, max_items_per_sync, \
                     sync_interval_minutes, sync_level, created_at, updated_at) \
                     VALUES ('BadSync', 'tmdb', 1, 'browse_only', 'movie', '{{}}', 0, 10, 0, 0, 20, 60, \
                     'delete_everything', '{now}', '{now}');"
                ))
                .await
            })
        })
        .await;
    assert!(bad_sync.is_err(), "invalid import_lists.sync_level must fail CHECK");

    let (list_id, _target_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("library_default".to_string()),
                    scan_label_mode: Set("auto".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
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
                    title: Set("Test Movie".to_string()),
                    sort_title: Set("test movie".to_string()),
                    status: Set("Released".to_string()),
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
                    folder_path: Set("Test Movie".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(0),
                    total_size_bytes: Set(0),
                    monitored_episode_count: Set(0),
                    available_episode_count: Set(0),
                    missing_monitored_count: Set(0),
                    cutoff_met: Set(false),
                    routing_mode: Set("auto".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let list = import_lists::ActiveModel {
                    name: Set("Track A List".to_string()),
                    provider: Set("tmdb".to_string()),
                    enabled: Set(true),
                    action: Set("add_to_library".to_string()),
                    media_filter: Set("movie".to_string()),
                    config_json: Set("{}".to_string()),
                    show_on_discover: Set(false),
                    discover_sort_order: Set(10),
                    shared_with_users: Set(false),
                    monitored: Set(true),
                    search_on_add: Set(false),
                    max_items_per_sync: Set(20),
                    sync_interval_minutes: Set(60),
                    sync_level: Set("remove_and_keep_files".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                import_list_managed_targets::ActiveModel {
                    import_list_id: Set(list.id),
                    version_target_id: Set(vt.id),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(550),
                    added_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((list.id, vt.id))
            })
        })
        .await
        .expect("insert import list provenance row");

    // Deleting the owning import list cascades to import_list_managed_targets.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                import_lists::Entity::delete_by_id(list_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    let remaining = import_list_managed_targets::Entity::find()
        .filter(import_list_managed_targets::Column::ImportListId.eq(list_id))
        .all(pools.read().conn())
        .await
        .unwrap();
    assert!(remaining.is_empty(), "deleting import_list must cascade provenance");

    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let steps_to_m0028 = (Migrator::migrations().len() - 27) as u32;
    Migrator::down(&conn, Some(steps_to_m0028))
        .await
        .expect("m0028::down must succeed cleanly");
    Migrator::up(&conn, None)
        .await
        .expect("m0028::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "zero FK violations after m0028 roundtrip");
}

#[tokio::test]
async fn m0032_pipeline_and_metadata_parity_constraints_and_down_up_roundtrip() {
    use marquee_db::entities::{
        activity_history, activity_history_episodes, download_blocklist,
        download_blocklist_episodes, download_clients, episodes, pending_delayed_grabs, seasons,
        tracked_downloads,
    };

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0032_parity.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    let (dc_id, hist_id, bl_id, item_id, vt_id, ep_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("M0032 Lib".to_string()),
                    media_type: Set("series".to_string()),
                    scan_quality_profile_mode: Set("best_match".to_string()),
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
                    path: Set("/media/m0032".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("M0032 Show".to_string()),
                    original_title: Set(Some("M0032 Original".to_string())),
                    sort_title: Set("m0032 show".to_string()),
                    status: Set("continuing".to_string()),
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
                    folder_path: Set("M0032 Show".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    tvdb_id: Set(Some(991122)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dc = download_clients::ActiveModel {
                    name: Set("M0032 qBit".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:8080".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    remove_completed: Set(false),
                    remove_failed: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let pdg = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(item.id),
                    version_target_id: Set(vt.id),
                    download_client_id: Set(Some(dc.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.mkv".to_string()),
                    download_url_enc: Set("enc:url".to_string()),
                    reason: Set("delay".to_string()),
                    published_at: Set(now),
                    grab_after_at: Set(now),
                    state: Set("pending".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                marquee_db::entities::pending_delayed_grab_episodes::ActiveModel {
                    pending_grab_id: Set(pdg.id),
                    episode_id: Set(ep.id),
                }
                .insert(tx)
                .await?;
                // Seed an imported_seeding row and confirm a new active row with same (client_id, external_id) succeeds.
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some("hash-m0032".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.mkv".to_string()),
                    state: Set("imported_seeding".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some("hash-m0032".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.regrab.mkv".to_string()),
                    state: Set("downloading".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let hist = activity_history::ActiveModel {
                    event_type: Set("grabbed".to_string()),
                    media_item_id: Set(Some(item.id)),
                    version_target_id: Set(Some(vt.id)),
                    source_title: Set("M0032.S01E01.mkv".to_string()),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_history_episodes::ActiveModel {
                    activity_history_id: Set(hist.id),
                    episode_id: Set(ep.id),
                }
                .insert(tx)
                .await?;
                let bl = download_blocklist::ActiveModel {
                    media_item_id: Set(Some(item.id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.bad.mkv".to_string()),
                    reason: Set("manual".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                download_blocklist_episodes::ActiveModel {
                    blocklist_id: Set(bl.id),
                    episode_id: Set(ep.id),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((dc.id, hist.id, bl.id, item.id, vt.id, ep.id))
            })
        })
        .await
        .expect("m0032 inserts including imported_seeding + active sibling must succeed");

    // A second downloading row with the same (client_id, external_id) must still be rejected.
    let dup_active = pools
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc_id)),
                    external_id: Set(Some("hash-m0032".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.dup.mkv".to_string()),
                    state: Set("downloading".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(
        dup_active.is_err(),
        "uq_td_active_client_ext must reject two active downloading rows"
    );

    // Deleting history/blocklist rows cascades to episode join tables.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                activity_history::Entity::delete_by_id(hist_id).exec(tx).await?;
                download_blocklist::Entity::delete_by_id(bl_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    assert!(
        activity_history_episodes::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        download_blocklist_episodes::Entity::find()
            .all(pools.read().conn())
            .await
            .unwrap()
            .is_empty()
    );

    // Re-populate both new episode join tables AND keep pending_delayed_grab_episodes populated
    // before running m0032::down(1) -> up(None) so down() is exercised with populated FK children.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let hist = activity_history::ActiveModel {
                    event_type: Set("grabbed".to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(vt_id)),
                    source_title: Set("M0032.S01E01.populated.mkv".to_string()),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_history_episodes::ActiveModel {
                    activity_history_id: Set(hist.id),
                    episode_id: Set(ep_id),
                }
                .insert(tx)
                .await?;
                let bl = download_blocklist::ActiveModel {
                    media_item_id: Set(Some(item_id)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("M0032.S01E01.populated.bad.mkv".to_string()),
                    reason: Set("manual".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                download_blocklist_episodes::ActiveModel {
                    blocklist_id: Set(bl.id),
                    episode_id: Set(ep_id),
                }
                .insert(tx)
                .await?;
                // Keep the colliding 'imported_seeding' + 'downloading' pair intact so m0032::down()
                // proves it normalizes colliding rows before recreating uq_td_active_client_ext.
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("re-seed populated FK children before m0032::down");
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        1,
        &[
            ("pending_delayed_grab_episodes", 1),
            ("activity_history", 1),
            ("download_blocklist", 1),
            ("tracked_downloads", 2),
        ],
    )
    .await;
}

#[tokio::test]
async fn wave8b_migration_downs_handle_populated_m0030_m0018_and_m0016_rows() {
    use marquee_db::migration::Migrator;
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{ConnectionTrait, DatabaseBackend, SqlxSqliteConnector, Statement};
    use sea_orm_migration::MigratorTrait;
    use std::str::FromStr;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("wave8b_downs.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let long_url = format!("enc:v3:{}", "a".repeat(600));
    pools
        .write_tx(|tx| {
            let long_url = long_url.clone();
            Box::pin(async move {
                // Seed a >512-char indexer (m0030::down)
                tx.execute_raw(Statement::from_sql_and_values(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO indexers (name, protocol, base_url, enabled, created_at, updated_at) \
                     VALUES ('LongUrlIdx', 'torrent_rss', ?, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    vec![long_url.into()],
                ))
                .await?;
                // Seed multi-issuer user_identities sharing (provider, provider_subject) (m0018::down)
                tx.execute_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO users (id, username, disabled, preferences_json, created_at, updated_at) \
                     VALUES ('u-w8b-1', 'w8b_u1', 0, '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'), \
                            ('u-w8b-2', 'w8b_u2', 0, '{}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
                ))
                .await?;
                tx.execute_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO user_identities (user_id, provider, provider_issuer, provider_subject, created_at, updated_at) \
                     VALUES ('u-w8b-1', 'oidc', 'https://idp-a.example', 'sub-42', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'), \
                            ('u-w8b-2', 'oidc', 'https://idp-b.example', 'sub-42', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
                ))
                .await?;
                // Seed m0016-only watchlist source ('mdblist') (m0016::down)
                tx.execute_raw(Statement::from_string(
                    DatabaseBackend::Sqlite,
                    "INSERT INTO user_watchlist_items (user_id, media_type, tmdb_id, title, source, added_at) \
                     VALUES ('u-w8b-1', 'movie', 603, 'Matrix', 'mdblist', '2026-01-01T00:00:00Z');",
                ))
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("seed wave8b rollback rows");
    pools.close_gracefully().await;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    // Roll back through m0030, m0018, and m0016 (to m0015), then re-apply all migrations.
    let steps_to_m0015 = (Migrator::migrations().len() - 15) as u32;
    Migrator::down(&conn, Some(steps_to_m0015))
        .await
        .expect("down through m0030, m0018, m0016 must succeed with populated rows");
    Migrator::up(&conn, None)
        .await
        .expect("up after wave8b rollback must succeed");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .unwrap();
    assert!(fk_rows.is_empty(), "zero FK violations after wave8b down/up");
}

#[tokio::test]
async fn m0033_library_daily_quality_profile_down_up_preserves_tables() {
    use marquee_db::entities::quality_profiles;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0033_daily_qp.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    let (weekly_id, daily_id, lib_id, rf_id, vt_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let weekly = quality_profiles::ActiveModel {
                    name: Set("TV Weekly".to_string()),
                    media_type: Set("series".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("simple".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let daily = quality_profiles::ActiveModel {
                    name: Set("TV Daily".to_string()),
                    media_type: Set("series".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("simple".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let lib = libraries::ActiveModel {
                    name: Set("TV Shows".to_string()),
                    media_type: Set("series".to_string()),
                    default_quality_profile_id: Set(Some(weekly.id)),
                    default_daily_quality_profile_id: Set(Some(daily.id)),
                    scan_quality_profile_mode: Set("library_default".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/tv-m0033".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Late Show".to_string()),
                    sort_title: Set("late show".to_string()),
                    status: Set("continuing".to_string()),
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
                    folder_path: Set("Late Show".to_string()),
                    quality_profile_id: Set(Some(daily.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((weekly.id, daily.id, lib.id, rf.id, vt.id))
            })
        })
        .await
        .expect("seed m0033 FK rows");
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        1,
        &[
            ("quality_profiles", 2),
            ("libraries", 1),
            ("root_folders", 1),
            ("media_items", 1),
            ("version_targets", 1),
        ],
    )
    .await;

    // Verify preserved library and child FK rows plus recreated indexes.
    use sea_orm::sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use sea_orm::{ConnectionTrait, DatabaseBackend, SqlxSqliteConnector, Statement};
    use std::str::FromStr;

    let opts = SqliteConnectOptions::from_str(&url)
        .unwrap()
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    let lib_after = libraries::Entity::find_by_id(lib_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("library preserved");
    assert_eq!(lib_after.default_quality_profile_id, Some(weekly_id));
    assert!(lib_after.is_default);
    assert!(root_folders::Entity::find_by_id(rf_id).one(&conn).await.unwrap().is_some());
    let vt_after = version_targets::Entity::find_by_id(vt_id)
        .one(&conn)
        .await
        .unwrap()
        .expect("version_target preserved");
    assert_eq!(vt_after.quality_profile_id, Some(daily_id));

    let indexes: Vec<String> = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'libraries'"
                .to_string(),
        ))
        .await
        .unwrap()
        .into_iter()
        .filter_map(|r| r.try_get_by_index::<String>(0).ok())
        .collect();
    for expected in [
        "idx_libraries_default_qp",
        "idx_libraries_scan_qp",
        "idx_libraries_default_daily_qp",
        "uq_libraries_default_per_media_type",
    ] {
        assert!(
            indexes.iter().any(|idx| idx == expected),
            "missing recreated index {expected}; got {indexes:?}"
        );
    }
}

#[tokio::test]
async fn migration_000034_down_up_preserves_tracked_downloads_and_children() {
    use marquee_db::entities::{
        active_download_claims, download_clients, episodes, seasons, tracked_download_episodes,
        tracked_downloads,
    };

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("m0034_test.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let td_id = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let dc = download_clients::ActiveModel {
                    name: Set("qBit m0034".to_string()),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://127.0.0.1:8080".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    remove_completed: Set(true),
                    remove_failed: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Dead Tracker Show".to_string()),
                    sort_title: Set("dead tracker show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Pilot".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td = tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Dead.Tracker.Show.S01E01.1080p".to_string()),
                    media_item_id: Set(Some(item.id)),
                    state: Set("imported_seeding".to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    fatal_tracker_error_since: Set(Some(now)),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                tracked_download_episodes::ActiveModel {
                    tracked_download_id: Set(td.id),
                    episode_id: Set(ep.id),
                }
                .insert(tx)
                .await?;
                active_download_claims::ActiveModel {
                    claim_key: Set(format!("item:{}:ep:{}", item.id, ep.id)),
                    tracked_download_id: Set(td.id),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(td.id)
            })
        })
        .await
        .expect("seed m0034 FK rows");
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        (marquee_db::migration::Migrator::migrations().len() - 33) as u32,
        &[
            ("download_clients", 1),
            ("seasons", 1),
            ("episodes", 1),
            ("tracked_downloads", 1),
            ("tracked_download_episodes", 1),
            ("active_download_claims", 1),
        ],
    )
    .await;

    let reopened = DbPools::connect_and_migrate(&url).await.unwrap();
    let td_after = tracked_downloads::Entity::find_by_id(td_id)
        .one(reopened.read().conn())
        .await
        .unwrap()
        .expect("tracked_downloads row preserved across m0034 down/up");
    assert_eq!(td_after.state, "imported_seeding");
    assert_eq!(td_after.fatal_tracker_error_since, None);
    reopened.close_gracefully().await;
}

#[tokio::test]
async fn migration_000035_down_up_preserves_notification_channels_and_media_items() {
    use chrono::Utc;
    use marquee_db::entities::{
        media_issue_comments, media_issue_watchers, media_issues, media_items,
        notification_channels, users,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("m0035_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();
    let ch_id = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let user = users::ActiveModel {
                    id: Set("00000000-0000-0000-0000-000000000035".to_string()),
                    username: Set("issue_tester".to_string()),
                    disabled: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Issue Test Movie".to_string()),
                    sort_title: Set("issue test movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ch = notification_channels::ActiveModel {
                    name: Set("Discord Issues".to_string()),
                    channel_type: Set("discord".to_string()),
                    enabled: Set(true),
                    allow_insecure_tls: Set(false),
                    on_grab: Set(false),
                    on_import: Set(false),
                    on_upgrade: Set(false),
                    on_rename: Set(false),
                    on_delete: Set(false),
                    on_download_failed: Set(false),
                    on_health_issue: Set(false),
                    on_request_pending: Set(false),
                    on_request_approved: Set(false),
                    on_request_declined: Set(false),
                    on_request_available: Set(false),
                    on_issue_created: Set(true),
                    on_issue_resolved: Set(true),
                    config_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let issue = media_issues::ActiveModel {
                    media_item_id: Set(item.id),
                    reported_by_user_id: Set(Some(user.id.clone())),
                    category: Set("audio".to_string()),
                    status: Set("open".to_string()),
                    description: Set("Audio desync".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_issue_watchers::ActiveModel {
                    issue_id: Set(issue.id),
                    user_id: Set(user.id.clone()),
                    created_at: Set(now),
                }
                .insert(tx)
                .await?;
                media_issue_comments::ActiveModel {
                    issue_id: Set(issue.id),
                    author_user_id: Set(Some(user.id)),
                    is_staff_only: Set(false),
                    body: Set("Happens at 12:30".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(ch.id)
            })
        })
        .await
        .expect("seed m0035 rows");
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        (marquee_db::migration::Migrator::migrations().len() - 34) as u32,
        &[("users", 1), ("media_items", 1), ("notification_channels", 1)],
    )
    .await;

    let reopened = DbPools::connect_and_migrate(&url).await.unwrap();
    let ch_after = notification_channels::Entity::find_by_id(ch_id)
        .one(reopened.read().conn())
        .await
        .unwrap()
        .expect("notification channel preserved across m0035 down/up");
    assert!(!ch_after.on_issue_created);
    assert!(!ch_after.on_issue_resolved);
    reopened.close_gracefully().await;
}

#[tokio::test]
async fn migration_000036_down_up_preserves_parent_tables() {
    use chrono::Utc;
    use marquee_db::entities::{
        libraries, media_items, media_servers, media_watch_state, media_watch_sync_cursors,
        retention_candidates, retention_history, retention_rules, root_folders, users,
        version_targets,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("m0036_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let user = users::ActiveModel {
                    id: Set("00000000-0000-0000-0000-000000000036".to_string()),
                    username: Set("retention_tester".to_string()),
                    disabled: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let srv = media_servers::ActiveModel {
                    name: Set("Plex m0036".to_string()),
                    server_type: Set("plex".to_string()),
                    base_url: Set("http://127.0.0.1:32400".to_string()),
                    enabled: Set(true),
                    allow_insecure_tls: Set(false),
                    notify_on_import: Set(true),
                    notify_on_upgrade: Set(true),
                    notify_on_rename: Set(true),
                    notify_on_delete: Set(true),
                    path_mappings_json: Set("[]".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let lib = libraries::ActiveModel {
                    name: Set("Movies m0036".to_string()),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/tmp/m0036-movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Retention Movie".to_string()),
                    sort_title: Set("retention movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tgt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("Retention Movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_watch_state::ActiveModel {
                    server_id: Set(srv.id),
                    media_item_id: Set(item.id),
                    episode_id: Set(None),
                    episode_scope_key: Set(0),
                    user_id: Set(Some(user.id)),
                    external_account_key: Set("1".to_string()),
                    play_count: Set(1),
                    in_progress: Set(false),
                    last_watched_at: Set(Some(now)),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_watch_sync_cursors::ActiveModel {
                    source_key: Set(format!("server:{}", srv.id)),
                    last_history_epoch: Set(Some(1_700_000_000)),
                    last_full_reconcile_at: Set(Some(now)),
                    last_sync_at: Set(Some(now)),
                    last_sync_ok: Set(true),
                    last_error: Set(None),
                }
                .insert(tx)
                .await?;
                let rule = retention_rules::ActiveModel {
                    name: Set("Watched Movies".to_string()),
                    enabled: Set(true),
                    dry_run: Set(true),
                    priority: Set(10),
                    trigger_mode: Set("scheduled".to_string()),
                    grace_days: Set(14),
                    scope_json: Set("{}".to_string()),
                    conditions_json: Set("{}".to_string()),
                    action_kind: Set("prune_target".to_string()),
                    keep_unmonitored_target: Set(false),
                    action_config_json: Set("{}".to_string()),
                    add_import_exclusion: Set(true),
                    respect_active_seeding: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                retention_candidates::ActiveModel {
                    rule_id: Set(rule.id),
                    media_item_id: Set(item.id),
                    version_target_id: Set(tgt.id),
                    state: Set("leaving_soon".to_string()),
                    matched_reason_json: Set("{}".to_string()),
                    reclaimable_bytes: Set(4096),
                    hardlinked_seeding: Set(false),
                    staged_at: Set(now),
                    scheduled_action_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                retention_history::ActiveModel {
                    rule_id: Set(Some(rule.id)),
                    rule_name: Set(rule.name),
                    media_item_id: Set(Some(item.id)),
                    title: Set(item.title),
                    media_type: Set("movie".to_string()),
                    action_kind: Set("prune_target".to_string()),
                    freed_bytes: Set(4096),
                    files_recycled: Set(1),
                    details_json: Set("{}".to_string()),
                    executed_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("seed m0036 rows");
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        (marquee_db::migration::Migrator::migrations().len() - 35) as u32,
        &[
            ("users", 1),
            ("media_servers", 1),
            ("media_items", 1),
            ("version_targets", 1),
        ],
    )
    .await;
}

#[tokio::test]
async fn migration_000037_allows_archived_request_status_and_preserves_fks() {
    use marquee_db::entities::{media_request_seasons, media_requests, quality_profiles, users};
    use sea_orm::PaginatorTrait;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("m0037_roundtrip.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let uid = uuid::Uuid::now_v7().to_string();
                users::ActiveModel {
                    id: Set(uid.clone()),
                    username: Set("archive_u".to_string()),
                    password_hash: Set(None),
                    disabled: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let qp = quality_profiles::ActiveModel {
                    name: Set("HD-1080p".to_string()),
                    media_type: Set("series".to_string()),
                    language: Set("original".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(100),
                    min_upgrade_increment: Set(1),
                    source: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let req = media_requests::ActiveModel {
                    user_id: Set(uid),
                    media_type: Set("series".to_string()),
                    tmdb_id: Set(1396),
                    title: Set("Breaking Bad".to_string()),
                    quality_profile_id: Set(qp.id),
                    status: Set("archived".to_string()),
                    source: Set("manual".to_string()),
                    monitor_future_seasons: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_request_seasons::ActiveModel {
                    request_id: Set(req.id),
                    season_number: Set(1),
                    status: Set("archived".to_string()),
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
        .expect("insert archived request and season");

    let count = media_requests::Entity::find()
        .count(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(count, 1);
    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        (marquee_db::migration::Migrator::migrations().len() - 36) as u32,
        &[("media_requests", 1), ("media_request_seasons", 1)],
    )
    .await;
}

#[tokio::test]
async fn migration_000038_subtitles_tables_constraints_and_down_up_parity() {
    use marquee_db::entities::{
        libraries, media_files, media_items, media_subtitles, root_folders, subtitle_blocklist,
        subtitle_history, subtitle_profile_assignments, subtitle_profile_items, subtitle_profiles,
        subtitle_providers, version_targets,
    };

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("m0038_subtitles.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let (lib_id, item_id, target_id, file_id, profile_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Sub Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/sub-movies".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Arrival".to_string()),
                    sort_title: Set("arrival".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set("Arrival (2016)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let file = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Arrival (2016).mkv".to_string()),
                    size_bytes: Set(1024),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                subtitle_providers::ActiveModel {
                    name: Set("OpenSubtitles Primary".to_string()),
                    provider_type: Set("opensubtitles".to_string()),
                    enabled: Set(true),
                    priority: Set(10),
                    base_url: Set("https://api.opensubtitles.com/api/v1".to_string()),
                    config_json: Set("{}".to_string()),
                    secret_enc: Set(Some("v2:dummy".to_string())),
                    allow_insecure_tls: Set(false),
                    consecutive_failures: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let profile = subtitle_profiles::ActiveModel {
                    name: Set("English + Forced".to_string()),
                    ignore_embedded_pgs: Set(true),
                    auto_sync_timing: Set(true),
                    strip_sdh_when_standard: Set(false),
                    upgrade_until_score: Set(100),
                    upgrade_window_days: Set(30),
                    hi_tag_style: Set("sdh".to_string()),
                    mark_default_flag: Set(false),
                    utf8_bom: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                subtitle_profile_items::ActiveModel {
                    profile_id: Set(profile.id),
                    language: Set("en".to_string()),
                    forced: Set(true),
                    hearing_impaired: Set("exclude".to_string()),
                    only_when_audio_mismatch: Set(false),
                    min_score: Set(70),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                subtitle_profile_assignments::ActiveModel {
                    scope_type: Set("library".to_string()),
                    library_id: Set(Some(lib.id)),
                    subtitle_profile_id: Set(Some(profile.id)),
                    disabled: Set(false),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_subtitles::ActiveModel {
                    media_file_id: Set(file.id),
                    source: Set("embedded".to_string()),
                    stream_index: Set(Some(2)),
                    language: Set("en".to_string()),
                    format: Set("srt".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                subtitle_history::ActiveModel {
                    media_file_id: Set(Some(file.id)),
                    media_item_id: Set(Some(item.id)),
                    action: Set("extracted".to_string()),
                    language: Set("en".to_string()),
                    forced: Set(true),
                    hearing_impaired: Set(false),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                subtitle_blocklist::ActiveModel {
                    media_file_id: Set(file.id),
                    provider_type: Set("subsource".to_string()),
                    provider_sub_id: Set("sub-42".to_string()),
                    language: Set("en".to_string()),
                    reason: Set(Some("out of sync".to_string())),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, item.id, target.id, file.id, profile.id))
            })
        })
        .await
        .expect("seed all 7 subtitle tables");

    // Verify CHECK & UNIQUE rejections on invalid enum / XOR / disabled / duplicate rows.
    let bad_provider = pools
        .write_tx(|tx| {
            Box::pin(async move {
                subtitle_providers::ActiveModel {
                    name: Set("Legacy Podnapisi".to_string()),
                    provider_type: Set("podnapisi".to_string()),
                    base_url: Set("https://www.podnapisi.net".to_string()),
                    config_json: Set("{}".to_string()),
                    enabled: Set(true),
                    priority: Set(50),
                    allow_insecure_tls: Set(false),
                    consecutive_failures: Set(0),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad_provider.is_err(), "podnapisi must be rejected by CHECK");

    let bad_assign_xor = pools
        .write_tx(|tx| {
            Box::pin(async move {
                subtitle_profile_assignments::ActiveModel {
                    scope_type: Set("media_item".to_string()),
                    library_id: Set(Some(lib_id)),
                    media_item_id: Set(Some(item_id)),
                    subtitle_profile_id: Set(Some(profile_id)),
                    disabled: Set(false),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad_assign_xor.is_err(), "XOR constraint must reject two scopes");

    let bad_assign_disabled = pools
        .write_tx(|tx| {
            Box::pin(async move {
                subtitle_profile_assignments::ActiveModel {
                    scope_type: Set("version_target".to_string()),
                    version_target_id: Set(Some(target_id)),
                    subtitle_profile_id: Set(Some(profile_id)),
                    disabled: Set(true),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(bad_assign_disabled.is_err(), "disabled must require NULL profile");

    let dup_block = pools
        .write_tx(|tx| {
            Box::pin(async move {
                subtitle_blocklist::ActiveModel {
                    media_file_id: Set(file_id),
                    provider_type: Set("subsource".to_string()),
                    provider_sub_id: Set("sub-42".to_string()),
                    language: Set("en".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(dup_block.is_err(), "duplicate blocklist entry must fail");

    pools.close_gracefully().await;

    let steps_to_0038 = (marquee_db::migration::Migrator::migrations().len() - 37) as u32;
    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        steps_to_0038,
        &[
            ("libraries", 1),
            ("media_items", 1),
            ("version_targets", 1),
            ("media_files", 1),
        ],
    )
    .await;
}

#[tokio::test]
async fn migration_000039_subtitle_skip_hardcoded_down_up_parity() {
    use marquee_db::entities::{
        libraries, subtitle_profile_assignments, subtitle_profile_items, subtitle_profiles,
    };

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0039_subtitle_skip_hardcoded.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    let (default_id, disabled_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Movies m0039".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let default_prof = subtitle_profiles::ActiveModel {
                    name: Set("Default Skip HC".to_string()),
                    ignore_embedded_pgs: Set(true),
                    auto_sync_timing: Set(true),
                    strip_sdh_when_standard: Set(false),
                    upgrade_until_score: Set(100),
                    upgrade_window_days: Set(30),
                    hi_tag_style: Set("sdh".to_string()),
                    mark_default_flag: Set(false),
                    utf8_bom: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let disabled_prof = subtitle_profiles::ActiveModel {
                    name: Set("Allow HC".to_string()),
                    ignore_embedded_pgs: Set(true),
                    skip_hardcoded_subs: Set(false),
                    auto_sync_timing: Set(true),
                    strip_sdh_when_standard: Set(false),
                    upgrade_until_score: Set(100),
                    upgrade_window_days: Set(30),
                    hi_tag_style: Set("sdh".to_string()),
                    mark_default_flag: Set(false),
                    utf8_bom: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                subtitle_profile_items::ActiveModel {
                    profile_id: Set(default_prof.id),
                    language: Set("en".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set("exclude".to_string()),
                    only_when_audio_mismatch: Set(false),
                    min_score: Set(70),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                subtitle_profile_assignments::ActiveModel {
                    scope_type: Set("library".to_string()),
                    library_id: Set(Some(lib.id)),
                    subtitle_profile_id: Set(Some(default_prof.id)),
                    disabled: Set(false),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<_, sea_orm::DbErr>((default_prof.id, disabled_prof.id))
            })
        })
        .await
        .expect("seed m0039 subtitle profiles and children");

    let read_default = subtitle_profiles::Entity::find_by_id(default_id)
        .one(pools.read().conn())
        .await
        .expect("read default profile")
        .expect("default profile exists");
    let read_disabled = subtitle_profiles::Entity::find_by_id(disabled_id)
        .one(pools.read().conn())
        .await
        .expect("read disabled profile")
        .expect("disabled profile exists");
    assert!(read_default.skip_hardcoded_subs, "DB default must be true");
    assert!(!read_disabled.skip_hardcoded_subs, "explicit false must persist");

    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        1,
        &[
            ("subtitle_profiles", 2),
            ("subtitle_profile_items", 1),
            ("subtitle_profile_assignments", 1),
        ],
    )
    .await;
}

#[tokio::test]
async fn migration_000040_mobile_device_sessions_constraints_and_down_up_parity() {
    use marquee_db::entities::{device_pairing_codes, sessions, users};

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0040_mobile_device_sessions.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();
    let uid = uuid::Uuid::new_v4().to_string();

    pools
        .write_tx(|tx| {
            let uid = uid.clone();
            Box::pin(async move {
                users::ActiveModel {
                    id: Set(uid.clone()),
                    username: Set("m0040_user".to_string()),
                    email: Set(None),
                    password_hash: Set(None),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;

                // Two web sessions with NULL refresh_token_hash must coexist.
                for idx in 0..2 {
                    sessions::ActiveModel {
                        id: Set(uuid::Uuid::new_v4().to_string()),
                        user_id: Set(uid.clone()),
                        token_hash: Set(format!("web_tok_{idx:060}")),
                        client_kind: Set("web".to_string()),
                        expires_at: Set(now + chrono::Duration::days(1)),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                // One mobile session with refresh token hash.
                sessions::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()),
                    user_id: Set(uid.clone()),
                    token_hash: Set(format!("mob_tok_{:056}", 1)),
                    client_kind: Set("mobile_ios".to_string()),
                    device_name: Set(Some("iPhone".to_string())),
                    device_model: Set(Some("iPhone 16 Pro".to_string())),
                    app_version: Set(Some("1.0.0".to_string())),
                    refresh_token_hash: Set(Some("ref_hash_unique_1".to_string())),
                    refresh_expires_at: Set(Some(now + chrono::Duration::days(90))),
                    expires_at: Set(now + chrono::Duration::hours(24)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                device_pairing_codes::ActiveModel {
                    flow: Set("web_qr".to_string()),
                    code_hash: Set("code_hash_m0040_1".to_string()),
                    user_id: Set(Some(uid)),
                    status: Set("pending".to_string()),
                    platform: Set(Some("ios".to_string())),
                    expires_at: Set(now + chrono::Duration::minutes(5)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .expect("seed m0040 rows");

    let bad_client = format!(
        "INSERT INTO sessions (id, user_id, token_hash, expires_at, created_at, client_kind) \
         VALUES ('{}', '{uid}', 'bad_client_tok', '{now}', '{now}', 'smart_fridge')",
        uuid::Uuid::new_v4()
    );
    crate::common::assert_rejected_sql(&pools, &bad_client, "invalid sessions.client_kind").await;

    let dup_refresh = format!(
        "INSERT INTO sessions (id, user_id, token_hash, expires_at, created_at, client_kind, refresh_token_hash) \
         VALUES ('{}', '{uid}', 'dup_ref_tok', '{now}', '{now}', 'mobile_android', 'ref_hash_unique_1')",
        uuid::Uuid::new_v4()
    );
    crate::common::assert_rejected_sql(&pools, &dup_refresh, "duplicate sessions.refresh_token_hash").await;

    let bad_flow = format!(
        "INSERT INTO device_pairing_codes (flow, code_hash, status, expires_at, created_at) \
         VALUES ('magic', 'bad_flow_hash', 'pending', '{now}', '{now}')"
    );
    crate::common::assert_rejected_sql(&pools, &bad_flow, "invalid device_pairing_codes.flow").await;

    let bad_status = format!(
        "INSERT INTO device_pairing_codes (flow, code_hash, status, expires_at, created_at) \
         VALUES ('web_qr', 'bad_status_hash', 'bogus', '{now}', '{now}')"
    );
    crate::common::assert_rejected_sql(&pools, &bad_status, "invalid device_pairing_codes.status").await;

    let bad_platform = format!(
        "INSERT INTO device_pairing_codes (flow, code_hash, status, platform, expires_at, created_at) \
         VALUES ('device_code', 'bad_plat_hash', 'pending', 'symbian', '{now}', '{now}')"
    );
    crate::common::assert_rejected_sql(&pools, &bad_platform, "invalid device_pairing_codes.platform").await;

    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        1,
        &[("users", 1), ("sessions", 3)],
    )
    .await;

    let reopened = DbPools::connect_and_migrate(&url)
        .await
        .expect("reopen after down/up");
    let has_prev_idx: Option<(String,)> = reopened
        .read()
        .conn()
        .query_one_raw(marquee_db::migration::sea_orm::Statement::from_string(
            marquee_db::migration::sea_orm::DbBackend::Sqlite,
            "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='sessions' AND name='idx_sessions_previous_refresh_token_hash'",
        ))
        .await
        .expect("query sqlite_master")
        .and_then(|row| row.try_get_by_index::<String>(0).ok().map(|v| (v,)));
    assert_eq!(
        has_prev_idx.as_ref().map(|r| r.0.as_str()),
        Some("idx_sessions_previous_refresh_token_hash"),
        "idx_sessions_previous_refresh_token_hash must exist after down/up"
    );
    reopened.close_gracefully().await;
}

#[tokio::test]
async fn migration_000041_mobile_push_and_inbox_constraints_and_down_up_parity() {
    use marquee_db::entities::{
        libraries, media_items, quality_profiles, root_folders, sessions, user_live_activities,
        user_notifications, user_push_devices, user_push_preferences, users, version_targets,
    };

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0041_mobile_push.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();
    let uid = uuid::Uuid::new_v4().to_string();
    let sid = uuid::Uuid::new_v4().to_string();
    let sid_cascade = uuid::Uuid::new_v4().to_string();

    let (dev_id, target_id) = pools
        .write_tx(|tx| {
            let uid = uid.clone();
            let sid = sid.clone();
            let sid_cascade = sid_cascade.clone();
            Box::pin(async move {
                users::ActiveModel {
                    id: Set(uid.clone()),
                    username: Set("m0041_user".to_string()),
                    email: Set(None),
                    password_hash: Set(None),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;

                for s_id in [&sid, &sid_cascade] {
                    sessions::ActiveModel {
                        id: Set(s_id.clone()),
                        user_id: Set(uid.clone()),
                        token_hash: Set(format!("tok_{s_id}")),
                        client_kind: Set("mobile_ios".to_string()),
                        expires_at: Set(now + chrono::Duration::hours(24)),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                }

                let lib = libraries::ActiveModel {
                    name: Set("M0041 Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    is_default: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/media/m0041".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let qp = quality_profiles::ActiveModel {
                    name: Set("M0041 Profile".to_string()),
                    media_type: Set("movie".to_string()),
                    mode: Set("simple".to_string()),
                    cutoff_quality: Set("webdl_1080p".to_string()),
                    upgrade_allowed: Set(false),
                    min_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("M0041 Film".to_string()),
                    sort_title: Set("m0041 film".to_string()),
                    year: Set(Some(2025)),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    quality_profile_id: Set(Some(qp.id)),
                    label: Set("1080p".to_string()),
                    folder_path: Set("/tmp/m0041".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let dev = user_push_devices::ActiveModel {
                    user_id: Set(uid.clone()),
                    session_id: Set(sid.clone()),
                    platform: Set("ios".to_string()),
                    transport: Set("relay".to_string()),
                    push_provider: Set("apns".to_string()),
                    apns_environment: Set("production".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let dev_cascade = user_push_devices::ActiveModel {
                    user_id: Set(uid.clone()),
                    session_id: Set(sid_cascade.clone()),
                    platform: Set("android".to_string()),
                    transport: Set("unified_push".to_string()),
                    push_provider: Set("unified_push".to_string()),
                    apns_environment: Set("production".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                user_push_preferences::ActiveModel {
                    user_id: Set(uid.clone()),
                    enabled: Set(true),
                    categories_json: Set("{}".to_string()),
                    quiet_hours_start_min: Set(Some(1320)),
                    quiet_hours_end_min: Set(Some(420)),
                    quiet_hours_tz: Set(Some("America/New_York".to_string())),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;

                user_live_activities::ActiveModel {
                    user_id: Set(uid.clone()),
                    device_id: Set(dev_cascade.id),
                    version_target_id: Set(target.id),
                    episode_id: Set(None),
                    push_token_enc: Set("enc_tok".to_string()),
                    last_stage: Set(Some("downloading".to_string())),
                    last_progress_pct: Set(Some(45)),
                    last_pushed_at: Set(Some(now)),
                    expires_at: Set(now + chrono::Duration::hours(6)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                user_notifications::ActiveModel {
                    user_id: Set(uid),
                    category: Set("request_pending".to_string()),
                    title: Set("New Request".to_string()),
                    body: Set("Requested by Alex".to_string()),
                    deep_link: Set(Some("marquee://request/1".to_string())),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<(i64, i64), sea_orm::DbErr>((dev.id, target.id))
            })
        })
        .await
        .expect("seed m0041 rows");

    // CHECK constraint rejections
    for (sql, label) in [
        (
            format!(
                "INSERT INTO user_push_devices (user_id, session_id, platform, transport, push_provider, apns_environment, created_at, updated_at) \
                 VALUES ('{uid}', '{sid}', 'windows', 'direct_poll', 'none', 'production', '{now}', '{now}')"
            ),
            "invalid platform",
        ),
        (
            format!(
                "INSERT INTO user_push_devices (user_id, session_id, platform, transport, push_provider, apns_environment, created_at, updated_at) \
                 VALUES ('{uid}', '{sid}', 'ios', 'sms', 'none', 'production', '{now}', '{now}')"
            ),
            "invalid transport",
        ),
        (
            format!(
                "INSERT INTO user_push_devices (user_id, session_id, platform, transport, push_provider, apns_environment, created_at, updated_at) \
                 VALUES ('{uid}', '{sid}', 'ios', 'relay', 'webpush', 'production', '{now}', '{now}')"
            ),
            "invalid push_provider",
        ),
        (
            format!(
                "INSERT INTO user_push_devices (user_id, session_id, platform, transport, push_provider, apns_environment, created_at, updated_at) \
                 VALUES ('{uid}', '{sid}', 'ios', 'relay', 'apns', 'staging', '{now}', '{now}')"
            ),
            "invalid apns_environment",
        ),
        (
            format!(
                "INSERT INTO user_live_activities (user_id, device_id, version_target_id, push_token_enc, last_stage, expires_at, created_at) \
                 VALUES ('{uid}', {dev_id}, {target_id}, 'enc', 'paused', '{now}', '{now}')"
            ),
            "invalid last_stage",
        ),
        (
            format!(
                "INSERT INTO user_live_activities (user_id, device_id, version_target_id, push_token_enc, last_progress_pct, expires_at, created_at) \
                 VALUES ('{uid}', {dev_id}, {target_id}, 'enc', 101, '{now}', '{now}')"
            ),
            "invalid last_progress_pct",
        ),
    ] {
        crate::common::assert_rejected_sql(&pools, &sql, label).await;
    }

    let bad_quiet = format!(
        "UPDATE user_push_preferences SET quiet_hours_start_min = 1440 WHERE user_id = '{uid}'"
    );
    crate::common::assert_rejected_sql(&pools, &bad_quiet, "invalid quiet_hours_start_min").await;

    // Deleting a session must cascade its user_push_devices AND user_live_activities.
    pools
        .write_tx(|tx| {
            let sid_cascade = sid_cascade.clone();
            Box::pin(async move {
                sessions::Entity::delete_by_id(&sid_cascade).exec(tx).await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete cascade session");
    let remaining_devices = user_push_devices::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    let remaining_activities = user_live_activities::Entity::find()
        .all(pools.read().conn())
        .await
        .unwrap();
    assert_eq!(remaining_devices.len(), 1);
    assert!(remaining_activities.is_empty());

    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(
        &url,
        1,
        &[("users", 1), ("sessions", 1)],
    )
    .await;
}

#[tokio::test]
async fn migration_000042_activity_monitors_constraints_and_down_up_parity() {
    use marquee_db::entities::activity_monitors;

    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("m0042_activity_monitors.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    let now = Utc::now().fixed_offset();

    pools
        .write_tx(|tx| {
            Box::pin(async move {
                activity_monitors::ActiveModel {
                    name: Set("Main Tracearr".to_string()),
                    monitor_type: Set("tracearr".to_string()),
                    base_url: Set("http://tracearr:3000".to_string()),
                    api_token_enc: Set("enc:tok1".to_string()),
                    allow_insecure_tls: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                activity_monitors::ActiveModel {
                    name: Set("Main Tautulli".to_string()),
                    monitor_type: Set("tautulli".to_string()),
                    base_url: Set("http://tautulli:8181".to_string()),
                    api_token_enc: Set("enc:tok2".to_string()),
                    allow_insecure_tls: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .expect("insert valid activity monitors");

    // CHECK constraint rejects unknown monitor_type.
    let bad_type = format!(
        "INSERT INTO activity_monitors (name, monitor_type, base_url, api_token_enc, allow_insecure_tls, enabled, created_at, updated_at) \
         VALUES ('Bad', 'jellystat', 'http://j:3000', 'enc:tok', 0, 1, '{now}', '{now}')"
    );
    crate::common::assert_rejected_sql(&pools, &bad_type, "invalid monitor_type").await;

    // UNIQUE constraint rejects duplicate name.
    let dup_name = format!(
        "INSERT INTO activity_monitors (name, monitor_type, base_url, api_token_enc, allow_insecure_tls, enabled, created_at, updated_at) \
         VALUES ('Main Tracearr', 'tracearr', 'http://t2:3000', 'enc:tok', 0, 1, '{now}', '{now}')"
    );
    crate::common::assert_rejected_sql(&pools, &dup_name, "duplicate activity monitor name").await;

    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(&url, 1, &[]).await;
}

#[tokio::test]
async fn m0043_subtitle_provider_sub_id_text_and_down_dedup() {
    use marquee_db::entities::{
        libraries, media_files, media_items, media_subtitles, root_folders, subtitle_blocklist,
        subtitle_history, version_targets,
    };
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("m0043.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url).await.expect("connect");

    let now = chrono::Utc::now().fixed_offset();
    let shared_prefix = "jimaku:".to_string() + &"a".repeat(121);
    let long_id_1 = format!("{shared_prefix}_first_release_suffix.ass");
    let long_id_2 = format!("{shared_prefix}_second_release_suffix.ass");
    assert!(long_id_1.len() > 140 && long_id_2.len() > 140);
    assert_eq!(&long_id_1[..128], &long_id_2[..128]);

    let (sub_id, hist_id, _bl1, _bl2) = pools
        .write_tx(|tx| {
            let long_id_1 = long_id_1.clone();
            let long_id_2 = long_id_2.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Anime".to_string()),
                    media_type: Set("anime".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/anime".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("anime".to_string()),
                    title: Set("Long Sub Test".to_string()),
                    sort_title: Set("long sub test".to_string()),
                    status: Set("continuing".to_string()),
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
                    label: Set("1080p".to_string()),
                    folder_path: Set("Long Sub Test".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mf = media_files::ActiveModel {
                    version_target_id: Set(vt.id),
                    relative_path: Set("ep01.mkv".to_string()),
                    size_bytes: Set(1024),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let sub = media_subtitles::ActiveModel {
                    media_file_id: Set(mf.id),
                    source: Set("provider".to_string()),
                    relative_path: Set(Some("ep01.ja.ass".to_string())),
                    language: Set("ja".to_string()),
                    format: Set("ass".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("jimaku".to_string())),
                    provider_sub_id: Set(Some(long_id_1.clone())),
                    is_upgradeable: Set(false),
                    timing_synced: Set(false),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let hist = subtitle_history::ActiveModel {
                    media_file_id: Set(Some(mf.id)),
                    media_item_id: Set(Some(item.id)),
                    action: Set("downloaded".to_string()),
                    language: Set("ja".to_string()),
                    forced: Set(false),
                    hearing_impaired: Set(false),
                    provider_type: Set(Some("jimaku".to_string())),
                    provider_sub_id: Set(Some(long_id_1.clone())),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let bl1 = subtitle_blocklist::ActiveModel {
                    media_file_id: Set(mf.id),
                    provider_type: Set("jimaku".to_string()),
                    provider_sub_id: Set(long_id_1),
                    language: Set("ja".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let bl2 = subtitle_blocklist::ActiveModel {
                    media_file_id: Set(mf.id),
                    provider_type: Set("jimaku".to_string()),
                    provider_sub_id: Set(long_id_2),
                    language: Set("ja".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((sub.id, hist.id, bl1.id, bl2.id))
            })
        })
        .await
        .expect("insert >128 char subtitle IDs");

    pools.close_gracefully().await;

    // Down rolls back m0044 + m0043, deduplicating the two colliding truncated blocklist entries and narrowing cleanly; up widens back.
    crate::common::assert_sqlite_migration_down_up_preserves_tables(&url, 2, &[]).await;

    let reopened = DbPools::connect_and_migrate(&url).await.expect("reconnect");
    let sub_after = media_subtitles::Entity::find_by_id(sub_id)
        .one(reopened.read().conn())
        .await
        .expect("read sub")
        .expect("sub preserved");
    assert_eq!(sub_after.provider_sub_id.as_deref(), Some(&long_id_1[..128]));
    let hist_after = subtitle_history::Entity::find_by_id(hist_id)
        .one(reopened.read().conn())
        .await
        .expect("read hist")
        .expect("hist preserved");
    assert_eq!(hist_after.provider_sub_id.as_deref(), Some(&long_id_1[..128]));
    let bl_after = subtitle_blocklist::Entity::find()
        .all(reopened.read().conn())
        .await
        .expect("read blocklist");
    assert_eq!(bl_after.len(), 1, "colliding blocklist rows deduplicated on down()");
    assert_eq!(bl_after[0].provider_sub_id, &long_id_1[..128]);
    reopened.close_gracefully().await;
}

#[tokio::test]
async fn migration_000044_quality_profile_default_label_preserves_fk_children_roundtrip() {
    use marquee_db::entities::{libraries, media_items, quality_profiles, root_folders, version_targets};

    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("mig_000044_default_label.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let now = Utc::now().fixed_offset();

    let (qp_id, lib_id, target_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::ActiveModel {
                    name: Set("Movies — 4K HDR".to_string()),
                    default_label: Set(Some("4K HDR".to_string())),
                    media_type: Set("movie".to_string()),
                    language: Set("any".to_string()),
                    mode: Set("simple".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("Bluray-2160p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("simple".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let lib = libraries::ActiveModel {
                    name: Set("4K Lib".to_string()),
                    media_type: Set("movie".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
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
                    path: Set("/media/4k".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K HDR".to_string()),
                    folder_path: Set("Dune (2021)".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((qp.id, lib.id, target.id))
            })
        })
        .await
        .expect("insert populated profile and FK children");

    pools.close_gracefully().await;

    crate::common::assert_sqlite_migration_down_up_preserves_tables(&url, 1, &[]).await;

    let reopened = DbPools::connect_and_migrate(&url).await.expect("reconnect");
    let qp_after = quality_profiles::Entity::find_by_id(qp_id)
        .one(reopened.read().conn())
        .await
        .unwrap()
        .expect("profile preserved");
    assert_eq!(qp_after.default_label, None, "re-added column defaults to NULL");
    let lib_after = libraries::Entity::find_by_id(lib_id)
        .one(reopened.read().conn())
        .await
        .unwrap()
        .expect("library preserved");
    assert_eq!(lib_after.default_quality_profile_id, Some(qp_id));
    let target_after = version_targets::Entity::find_by_id(target_id)
        .one(reopened.read().conn())
        .await
        .unwrap()
        .expect("version target preserved");
    assert_eq!(target_after.quality_profile_id, Some(qp_id));
    reopened.close_gracefully().await;
}




