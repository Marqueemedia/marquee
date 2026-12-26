//! Unit tests for SQLite snapshot validation, staged restore swaps, offline restore, and WAL checkpointing.

use std::sync::Arc;

use chrono::Utc;
use sea_orm::sqlx::{Connection as _, Row as _, SqliteConnection, sqlite::SqliteConnectOptions};
use tempfile::TempDir;

use super::swap::{checkpoint_live_wal_best_effort, swap_sqlite_database_file};
use super::*;
use crate::{ConfigStore, SecretKey, SecretKeySource, SettingsService};

#[tokio::test]
async fn validate_sqlite_snapshot_file_accepts_valid_and_rejects_bad_future_or_wal_snapshots() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("valid.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key);
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let sys = SystemService::new(
        pools.clone(),
        cfg,
        settings,
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );
    let snap = sys.create_database_backup(Some("valid")).await.unwrap();
    let snap_path = sys.backup_dir().join(&snap.filename);

    validate_sqlite_snapshot_file(&snap_path)
        .await
        .expect("valid Marquee DB snapshot must pass validation");

    // Adjacent non-empty -wal file rejected.
    let mut wal_path = snap_path.as_os_str().to_os_string();
    wal_path.push("-wal");
    std::fs::write(&wal_path, b"pending-wal-frame").unwrap();
    assert!(matches!(
        validate_sqlite_snapshot_file(&snap_path).await,
        Err(CoreError::Validation { .. })
    ));
    let _ = std::fs::remove_file(&wal_path);

    // Random bytes rejected.
    let random_path = dir.path().join("random.sqlite");
    std::fs::write(&random_path, b"not a sqlite file at all, just random bytes").unwrap();
    assert!(matches!(
        validate_sqlite_snapshot_file(&random_path).await,
        Err(CoreError::Validation { .. })
    ));

    // Foreign SeaORM DB with seaql_migrations row rejected.
    let foreign_path = dir.path().join("foreign.sqlite");
    let opts = SqliteConnectOptions::new()
        .filename(&foreign_path)
        .create_if_missing(true);
    let mut conn = SqliteConnection::connect_with(&opts).await.unwrap();
    sea_orm::sqlx::query(
        "CREATE TABLE seaql_migrations (version TEXT PRIMARY KEY, applied_at INTEGER)",
    )
    .execute(&mut conn)
    .await
    .unwrap();
    sea_orm::sqlx::query("INSERT INTO seaql_migrations (version, applied_at) VALUES ('m99999999_future', 0)")
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
    assert!(matches!(
        validate_sqlite_snapshot_file(&foreign_path).await,
        Err(CoreError::Validation { .. })
    ));

    // Unknown future migration injected into a valid copy is rejected.
    let future_copy = dir.path().join("future.sqlite");
    std::fs::copy(&snap_path, &future_copy).unwrap();
    let fopts = SqliteConnectOptions::new().filename(&future_copy);
    let mut fconn = SqliteConnection::connect_with(&fopts).await.unwrap();
    sea_orm::sqlx::query("INSERT INTO seaql_migrations (version, applied_at) VALUES ('m20990101_000001_future', 0)")
        .execute(&mut fconn)
        .await
        .unwrap();
    fconn.close().await.unwrap();
    assert!(matches!(
        validate_sqlite_snapshot_file(&future_copy).await,
        Err(CoreError::Validation { .. })
    ));

    #[cfg(unix)]
    {
        let link_path = dir.path().join("symlink.sqlite");
        std::os::unix::fs::symlink(&snap_path, &link_path).unwrap();
        assert!(matches!(
            validate_sqlite_snapshot_file(&link_path).await,
            Err(CoreError::Validation { .. })
        ));
    }

    pools.close_gracefully().await;
}

#[tokio::test]
async fn staged_restore_startup_swap_and_offline_restore_preserve_data_and_clean_sidecars() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("marquee.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let key = Arc::new(SecretKey::ephemeral_for_tests());

    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let cfg = ConfigStore::new(pools.clone(), key.clone());
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let mut gen_before = settings.get_general().await.unwrap();
    gen_before.instance_name = "Restored Original".to_string();
    settings.update_general(gen_before).await.unwrap();

    let sys = SystemService::new(
        pools.clone(),
        cfg.clone(),
        settings.clone(),
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );
    let snap = sys.create_database_backup(Some("golden")).await.unwrap();

    let mut gen_after = settings.get_general().await.unwrap();
    gen_after.instance_name = "Mutated After Snapshot".to_string();
    settings.update_general(gen_after).await.unwrap();

    assert!(sys.staged_database_restore().await.is_none());
    let staged = sys.stage_database_restore(&snap.filename).await.unwrap();
    assert_eq!(staged.source_filename, snap.filename);
    sys.cancel_staged_database_restore().await.unwrap();
    assert!(sys.staged_database_restore().await.is_none());
    assert!(!dir.path().join(PENDING_DB_RESTORE_FILENAME).exists());
    assert!(!dir.path().join(PENDING_DB_RESTORE_META_FILENAME).exists());

    let _staged = sys.stage_database_restore(&snap.filename).await.unwrap();
    pools.close_gracefully().await;

    let wal_path = dir.path().join("marquee.sqlite-wal");
    let shm_path = dir.path().join("marquee.sqlite-shm");
    let journal_path = dir.path().join("marquee.sqlite-journal");
    std::fs::write(&wal_path, b"stale-wal-bytes").unwrap();
    std::fs::write(&shm_path, b"stale-shm-bytes").unwrap();
    std::fs::write(&journal_path, b"stale-journal-bytes").unwrap();

    let applied = apply_staged_database_restore_if_pending(dir.path(), sys.backup_dir(), &url)
        .await
        .unwrap()
        .expect("staged restore should have been applied");
    let pre_restore = applied.pre_restore_backup_path.unwrap();
    assert!(pre_restore.is_file());
    assert!(!wal_path.exists());
    assert!(!shm_path.exists());
    assert!(!journal_path.exists());

    let pools2 = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let cfg2 = ConfigStore::new(pools2.clone(), key.clone());
    let settings2 = SettingsService::new(
        cfg2,
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    assert_eq!(
        settings2.get_general().await.unwrap().instance_name,
        "Restored Original"
    );
    pools2.close_gracefully().await;

    let offline = restore_sqlite_database_offline(dir.path(), sys.backup_dir(), &url, &pre_restore)
        .await
        .unwrap();
    assert!(pre_restore.is_file());
    assert!(offline.pre_restore_backup_path.is_some());

    let pools3 = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let cfg3 = ConfigStore::new(pools3.clone(), key);
    let settings3 = SettingsService::new(
        cfg3,
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    assert_eq!(
        settings3.get_general().await.unwrap().instance_name,
        "Mutated After Snapshot"
    );
    pools3.close_gracefully().await;
}

#[test]
fn swap_sqlite_database_file_leaves_live_db_intact_when_staging_fails() {
    let dir = TempDir::new().unwrap();
    let backup_dir = dir.path().join("backups");
    let live_db = dir.path().join("marquee.sqlite");
    let original_bytes = b"live-db-bytes-must-survive";
    std::fs::write(&live_db, original_bytes).unwrap();

    let missing_src = dir.path().join("does-not-exist.sqlite");
    for move_source in [false, true] {
        assert!(swap_sqlite_database_file(&missing_src, &live_db, &backup_dir, move_source).is_err());
        assert_eq!(std::fs::read(&live_db).unwrap(), original_bytes);
    }

    #[cfg(unix)]
    {
        let target = dir.path().join("real.sqlite");
        std::fs::write(&target, b"replacement").unwrap();
        let sym_src = dir.path().join("link.sqlite");
        std::os::unix::fs::symlink(&target, &sym_src).unwrap();
        for move_source in [false, true] {
            assert!(swap_sqlite_database_file(&sym_src, &live_db, &backup_dir, move_source).is_err());
            assert_eq!(std::fs::read(&live_db).unwrap(), original_bytes);
        }
    }
}

#[tokio::test]
async fn checkpoint_live_wal_preserves_uncheckpointed_rows_in_pre_restore_backup() {
    use sea_orm::sqlx::sqlite::SqliteJournalMode;

    let dir = TempDir::new().unwrap();
    let backup_dir = dir.path().join("backups");
    let live_db = dir.path().join("marquee.sqlite");

    let opts = SqliteConnectOptions::new()
        .filename(&live_db)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .pragma("wal_autocheckpoint", "0");
    let mut writer = SqliteConnection::connect_with(&opts).await.unwrap();
    let reader_opts = SqliteConnectOptions::new()
        .filename(&live_db)
        .read_only(true);
    let reader = SqliteConnection::connect_with(&reader_opts).await.unwrap();

    sea_orm::sqlx::query("CREATE TABLE wal_probe (val TEXT NOT NULL)")
        .execute(&mut writer)
        .await
        .unwrap();
    sea_orm::sqlx::query("INSERT INTO wal_probe (val) VALUES ('uncheckpointed-row')")
        .execute(&mut writer)
        .await
        .unwrap();
    drop(writer);
    drop(reader);

    let wal_path = dir.path().join("marquee.sqlite-wal");
    if !wal_path.exists() || std::fs::metadata(&wal_path).unwrap().len() == 0 {
        checkpoint_live_wal_best_effort(&live_db).await;
        return;
    }

    checkpoint_live_wal_best_effort(&live_db).await;
    let replacement = dir.path().join("replacement.sqlite");
    std::fs::write(&replacement, b"SQLite format 3\0").unwrap();
    let pre_restore = swap_sqlite_database_file(&replacement, &live_db, &backup_dir, false)
        .unwrap()
        .unwrap();

    let verify_opts = SqliteConnectOptions::new()
        .filename(&pre_restore)
        .read_only(true)
        .immutable(true);
    let mut verify_conn = SqliteConnection::connect_with(&verify_opts).await.unwrap();
    let row = sea_orm::sqlx::query("SELECT val FROM wal_probe")
        .fetch_one(&mut verify_conn)
        .await
        .unwrap();
    let val: String = row.try_get(0).unwrap();
    assert_eq!(val, "uncheckpointed-row");
    let _ = verify_conn.close().await;
}
