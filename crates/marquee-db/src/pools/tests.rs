//! Unit tests for dual-engine connection pools, SQLite FS helpers, and transient retry logic.
//!
//! Covers SQLite URL round-tripping, network-FS mountinfo detection, mmap/max-connection config
//! resolution, `VACUUM INTO` snapshot permissions, and `write_tx_retry` error classification.
//! Does *not* test live PostgreSQL parity (`tests/schema_and_pools/`).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use sea_orm::DbErr;

use super::sqlite_fs::{detect_network_fs_from_mountinfo, strip_ascii_prefix};
use super::tx::is_transient_error_text;
use super::{
    DEFAULT_PG_MAX_CONNECTIONS, DEFAULT_SQLITE_MMAP_SIZE, DbPools, MAX_PG_MAX_CONNECTIONS,
    MIN_PG_MAX_CONNECTIONS, is_transient_db_err, normalize_sqlite_url,
    replace_postgres_url_database, resolve_pg_max_connections, resolve_sqlite_mmap_size,
    sqlite_path_from_url, sqlite_url_for_path, validate_isolated_pg_test_db_name,
};

#[test]
fn sqlite_path_from_url_handles_standard_case_and_percent_encoded_forms() {
    assert_eq!(
        sqlite_path_from_url("sqlite:///data/marquee.db?mode=rwc").as_deref(),
        Some("/data/marquee.db")
    );
    assert_eq!(
        sqlite_path_from_url("SQLITE:///data/my%20media/marquee.db?mode=rwc").as_deref(),
        Some("/data/my media/marquee.db")
    );
    assert_eq!(
        sqlite_path_from_url("sqlite:FILE:/data/marquee.db?mode=rwc").as_deref(),
        Some("/data/marquee.db")
    );
    assert_eq!(sqlite_path_from_url("sqlite::memory:"), None);
    assert_eq!(
        sqlite_path_from_url("sqlite:file::memory:?cache=shared"),
        None
    );
    assert_eq!(sqlite_path_from_url("postgres://user:pass@host/db"), None);
}

#[test]
fn sqlite_url_for_path_round_trips_hash_question_and_literal_percent() {
    let tricky = Path::new("/srv/media #1/100%20test?dir/marquee.sqlite");
    let url = sqlite_url_for_path(tricky);
    assert_eq!(
        url,
        "sqlite:///srv/media%20%231/100%2520test%3Fdir/marquee.sqlite?mode=rwc"
    );
    assert_eq!(
        sqlite_path_from_url(&url).as_deref(),
        Some("/srv/media #1/100%20test?dir/marquee.sqlite")
    );

    let relative = Path::new("./config/marquee.sqlite");
    let rel_url = sqlite_url_for_path(relative);
    assert_eq!(rel_url, "sqlite://./config/marquee.sqlite?mode=rwc");
    assert_eq!(
        sqlite_path_from_url(&rel_url).as_deref(),
        Some("./config/marquee.sqlite")
    );
}

#[tokio::test]
async fn ensure_sqlite_parent_dir_rejects_traversal_and_nul() {
    for bad in [
        "sqlite:///tmp/../etc/marquee.db?mode=rwc",
        "sqlite:///tmp/%2e%2e/etc/marquee.db?mode=rwc",
        "sqlite:///tmp/dir%00bad/marquee.db?mode=rwc",
    ] {
        assert!(
            super::ensure_sqlite_parent_dir(bad).await.is_err(),
            "expected rejection for {bad}"
        );
    }
}

#[tokio::test]
async fn sqlite_url_for_path_opens_real_db_with_special_characters() {
    let tmp = tempfile::tempdir().unwrap();
    let tricky_dir = tmp.path().join("cfg #1 %20 ?query");
    let db_path = tricky_dir.join("marquee.sqlite");
    let url = sqlite_url_for_path(&db_path);
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    assert!(
        db_path.is_file(),
        "expected SQLite file at {}",
        db_path.display()
    );
    pools.close_gracefully().await;
}

#[test]
fn normalize_sqlite_url_distinguishes_memory_from_path_substrings() {
    let (norm_mem, is_mem, can_split) = normalize_sqlite_url("sqlite::memory:");
    assert!(is_mem);
    assert!(can_split);
    assert!(norm_mem.starts_with("sqlite:file:marquee-mem-"));
    assert!(norm_mem.ends_with("?mode=memory&cache=shared"));

    let (_, is_dir_mem, _) =
        normalize_sqlite_url("sqlite:///tmp/mode=memory_dir/marquee.db?mode=rwc");
    assert!(!is_dir_mem);

    let (_, is_uri_mem, can_split_shared) =
        normalize_sqlite_url("sqlite:file:custom?mode=memory&cache=shared");
    assert!(is_uri_mem);
    assert!(can_split_shared);

    let (_, is_uri_mem2, can_split_private) =
        normalize_sqlite_url("sqlite:file:custom?mode=memory");
    assert!(is_uri_mem2);
    assert!(!can_split_private);
}

#[test]
fn detect_network_fs_from_mountinfo_identifies_remote_and_local_mounts() {
    let sample = "\
22 1 0:21 / / rw,relatime shared:1 - overlay overlay rw,lowerdir=/a,upperdir=/b
30 22 8:1 / /local rw,relatime - ext4 /dev/sda1 rw
41 22 0:42 / /mnt/nas\\040share rw,relatime - nfs4 192.168.1.10:/volume1/config rw
42 22 0:43 / /mnt/smb rw,relatime - cifs //nas/config rw
43 22 0:44 / /mnt/smb3 rw,relatime - smb3 //nas/config3 rw
44 22 0:45 / /mnt/ssh rw,relatime - fuse.sshfs user@host:/cfg rw
45 22 0:46 / /mnt/rclone rw,relatime - fuse.rclone remote:bucket rw
46 41 8:2 / /mnt/nas\\040share/local_nvme rw,relatime - ext4 /dev/nvme0n1p1 rw
";
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/local/marquee")),
        None
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/config")),
        None
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/nas share/config")).as_deref(),
        Some("nfs4")
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb/app")).as_deref(),
        Some("cifs")
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb3/app")).as_deref(),
        Some("smb3")
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/ssh/app")).as_deref(),
        Some("fuse.sshfs")
    );
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/rclone/app")).as_deref(),
        Some("fuse.rclone")
    );
    // Most-specific local mount nested under NFS must override the NFS parent.
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/nas share/local_nvme/db")),
        None
    );
    // Path prefix boundary check: /mnt/smb_other must not match /mnt/smb.
    assert_eq!(
        detect_network_fs_from_mountinfo(sample, Path::new("/mnt/smb_other")),
        None
    );
}

#[test]
fn resolve_sqlite_mmap_size_handles_override_network_fs_and_invalid_values() {
    assert_eq!(
        resolve_sqlite_mmap_size(None, false),
        DEFAULT_SQLITE_MMAP_SIZE
    );
    assert_eq!(
        resolve_sqlite_mmap_size(Some(""), false),
        DEFAULT_SQLITE_MMAP_SIZE
    );
    assert_eq!(resolve_sqlite_mmap_size(None, true), 0);
    assert_eq!(resolve_sqlite_mmap_size(Some(""), true), 0);
    assert_eq!(resolve_sqlite_mmap_size(Some("0"), false), 0);
    assert_eq!(resolve_sqlite_mmap_size(Some(" 67108864 "), true), 67_108_864);
    assert_eq!(
        resolve_sqlite_mmap_size(Some("not-a-num"), false),
        DEFAULT_SQLITE_MMAP_SIZE
    );
    assert_eq!(resolve_sqlite_mmap_size(Some("not-a-num"), true), 0);
    assert_eq!(
        resolve_sqlite_mmap_size(Some("-1"), false),
        DEFAULT_SQLITE_MMAP_SIZE
    );
}

#[test]
fn resolve_pg_max_connections_clamps_and_handles_invalid_values() {
    assert_eq!(resolve_pg_max_connections(None), DEFAULT_PG_MAX_CONNECTIONS);
    assert_eq!(
        resolve_pg_max_connections(Some("")),
        DEFAULT_PG_MAX_CONNECTIONS
    );
    assert_eq!(resolve_pg_max_connections(Some("1")), MIN_PG_MAX_CONNECTIONS);
    assert_eq!(resolve_pg_max_connections(Some(" 32 ")), 32);
    assert_eq!(
        resolve_pg_max_connections(Some("999")),
        MAX_PG_MAX_CONNECTIONS
    );
    assert_eq!(
        resolve_pg_max_connections(Some("invalid")),
        DEFAULT_PG_MAX_CONNECTIONS
    );
}

#[test]
fn transient_error_classifier_distinguishes_retryable_from_permanent() {
    assert!(is_transient_db_err(&DbErr::Custom(
        "SQLITE_BUSY: database is locked".to_string()
    )));
    assert!(is_transient_db_err(&DbErr::Custom(
        "SQLITE_LOCKED: database table is locked".to_string()
    )));
    assert!(is_transient_db_err(&DbErr::Custom(
        "PgDatabaseError { code: \"40P01\", message: \"deadlock detected\" }".to_string()
    )));
    assert!(is_transient_db_err(&DbErr::Custom(
        "PgDatabaseError { code: \"40001\", message: \"could not serialize access\" }"
            .to_string()
    )));
    assert!(is_transient_error_text("SQLSTATE 40001"));
    assert!(is_transient_error_text("SQLSTATE 40P01"));
    assert!(is_transient_error_text("database error (40001)"));
    assert!(is_transient_error_text("database error (40P01)"));

    assert!(!is_transient_db_err(&DbErr::Custom(
        "UNIQUE constraint failed: users.username (code: 2067)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "FOREIGN KEY constraint failed (code: 787)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "CHECK constraint failed: size_bytes >= 0 (code: 275)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "duplicate key value violates unique constraint (23505)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "insert or update on table violates foreign key constraint (23503)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "null value in column violates not-null constraint (23502)".to_string()
    )));
    assert!(!is_transient_db_err(&DbErr::Custom(
        "new row violates check constraint (23514)".to_string()
    )));
    assert!(!is_transient_error_text(
        "Validation { message: \"database is locked\", field: Some(\"name\") }"
    ));
    assert!(!is_transient_error_text("failed item 40001"));
    assert!(!is_transient_error_text("External(\"database is locked\")"));
    assert!(!is_transient_error_text("Io(\"database is locked\")"));
    assert!(!is_transient_error_text("CoreError::Io(\"database is locked\")"));
    assert!(is_transient_error_text("audio(5) database is locked"));
    assert!(is_transient_error_text("ratio(5) SQLITE_BUSY: database is locked"));

    // Wave 8A: hyphenated PG not-null, detail=(40001), SQLite extended codes, sqlx::Error::Io
    assert!(!is_transient_error_text(
        "null value in column \"name\" violates not-null constraint"
    ));
    assert!(!is_transient_error_text(
        "PgDatabaseError { code: \"23P01\", detail: Some(\"Key (id)=(40001) conflicts\") }"
    ));
    assert!(!is_transient_error_text(
        "error communicating with database: connection reset by peer"
    ));
    assert!(is_transient_error_text(
        "SqliteError { code: 261, message: \"database is locked\" }"
    ));
    assert!(is_transient_error_text("SQLite error (code: 261)"));
    assert!(is_transient_error_text(
        "SqliteError { code: 517, message: \"busy\" }"
    ));
    assert!(is_transient_error_text(
        "PgDatabaseError { code: \"40P01\", message: \"Verklemmung entdeckt\" }"
    ));
    assert!(!is_transient_db_err(&DbErr::Exec(
        sea_orm::RuntimeErr::SqlxError(
            sea_orm::sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "database is locked",
            ))
            .into(),
        )
    )));
}

#[tokio::test]
async fn write_tx_retry_preserves_inner_debug_sqlstate_through_anyhow() {
    #[derive(Debug)]
    struct MockPgDeadlock {
        #[allow(dead_code)]
        code: &'static str,
        message: &'static str,
    }
    impl std::fmt::Display for MockPgDeadlock {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            // Mirrors `PgDatabaseError::Display`: omits SQLSTATE completely.
            f.write_str(self.message)
        }
    }
    impl std::error::Error for MockPgDeadlock {}

    let pools = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = attempts.clone();
    // Simulate a non-English PG 40P01 wrapped in `anyhow::Error` where Display omits SQLSTATE
    // but alternate Debug (`{err:#?}`) preserves `code: "40P01"`.
    let res: Result<(), anyhow::Error> = pools
        .write_tx_retry(|_tx| {
            let attempts_c = attempts_c.clone();
            Box::pin(async move {
                let n = attempts_c.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    Err(anyhow::Error::new(MockPgDeadlock {
                        code: "40P01",
                        message: "Verklemmung entdeckt",
                    })
                    .context("outer op failed"))
                } else {
                    Ok(())
                }
            })
        })
        .await;
    assert!(res.is_ok());
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    pools.close_gracefully().await;
}

#[tokio::test]
async fn write_tx_retry_retries_transient_errors_and_stops_on_permanent_errors() {
    use sea_orm::{ConnectionTrait, Statement};

    let pools = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
    let backend = pools.read().conn().get_database_backend();

    // 1. Transient error fails twice (rolling back partial writes each time), succeeds on 3rd attempt.
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = attempts.clone();
    let val: i32 = pools
        .write_tx_retry(|tx| {
            let attempts_c = attempts_c.clone();
            Box::pin(async move {
                let n = attempts_c.fetch_add(1, Ordering::SeqCst);
                tx.execute_raw(Statement::from_string(
                    backend,
                    "INSERT INTO tags (name, created_at) VALUES ('retry-rollback-check', '2026-01-01T00:00:00Z')",
                ))
                .await?;
                if n < 2 {
                    Err(DbErr::Custom("SQLITE_BUSY: database is locked".to_string()))
                } else {
                    Ok(42)
                }
            })
        })
        .await
        .unwrap();
    assert_eq!(val, 42);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    // 2. Exhausting retries runs 1 initial + 3 retries = 4 total attempts.
    let pg_attempts = Arc::new(AtomicUsize::new(0));
    let pg_attempts_c = pg_attempts.clone();
    let err = pools
        .write_tx_retry::<_, (), DbErr>(|_tx| {
            let pg_attempts_c = pg_attempts_c.clone();
            Box::pin(async move {
                pg_attempts_c.fetch_add(1, Ordering::SeqCst);
                Err(DbErr::Custom(
                    "PgDatabaseError { code: \"40P01\", message: \"deadlock detected\" }"
                        .to_string(),
                ))
            })
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("40P01"));
    assert_eq!(pg_attempts.load(Ordering::SeqCst), 4);

    // 3. Unique constraint violation is never retried (exact 1 attempt).
    let perm_attempts = Arc::new(AtomicUsize::new(0));
    let perm_attempts_c = perm_attempts.clone();
    let perm_err = pools
        .write_tx_retry::<_, (), DbErr>(|_tx| {
            let perm_attempts_c = perm_attempts_c.clone();
            Box::pin(async move {
                perm_attempts_c.fetch_add(1, Ordering::SeqCst);
                Err(DbErr::Custom(
                    "UNIQUE constraint failed: users.username (code: 2067)".to_string(),
                ))
            })
        })
        .await
        .unwrap_err();
    assert!(perm_err.to_string().contains("UNIQUE"));
    assert_eq!(perm_attempts.load(Ordering::SeqCst), 1);

    // 4. Real SQLite CHECK constraint violation fails immediately on attempt 1.
    let chk_attempts = Arc::new(AtomicUsize::new(0));
    let chk_attempts_c = chk_attempts.clone();
    let chk_err = pools
        .write_tx_retry::<_, (), DbErr>(|tx| {
            let chk_attempts_c = chk_attempts_c.clone();
            Box::pin(async move {
                chk_attempts_c.fetch_add(1, Ordering::SeqCst);
                tx.execute_raw(Statement::from_string(
                    backend,
                    "INSERT INTO outbox_events (topic, payload_json, state, attempts, next_attempt_at, created_at) \
                     VALUES ('test', '{}', 'pending', -1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                ))
                .await?;
                Ok(())
            })
        })
        .await;
    assert!(chk_err.is_err());
    assert_eq!(chk_attempts.load(Ordering::SeqCst), 1);

    pools.close_gracefully().await;
}

#[test]
fn strip_ascii_prefix_handles_non_ascii_database_urls_without_panicking() {
    assert_eq!(
        strip_ascii_prefix("sqlite:日本語/marquee.db", "sqlite://"),
        None
    );
    assert_eq!(
        strip_ascii_prefix("sqlite:日本語/marquee.db", "sqlite:"),
        Some("日本語/marquee.db")
    );
    assert_eq!(
        strip_ascii_prefix("日本語/marquee.db", "sqlite://"),
        None
    );
    let (norm, is_mem, _) = normalize_sqlite_url("sqlite:日本語/marquee.db");
    assert!(!is_mem);
    assert!(norm.contains("日本語/marquee.db"));
}

#[cfg(unix)]
#[tokio::test]
async fn fresh_file_sqlite_db_is_created_with_0600_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("secure.sqlite");
    let url = sqlite_url_for_path(&db_path);
    let pools = DbPools::connect_and_migrate(&url).await.unwrap();
    let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "expected 0600 on fresh SQLite DB, got {mode:04o}"
    );
    pools.close_gracefully().await;
}

#[tokio::test]
async fn vacuum_into_sqlite_produces_readable_consistent_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("source.sqlite");
    let snap_path = dir.path().join("snapshot.sqlite");
    let pools = DbPools::connect_and_migrate(&sqlite_url_for_path(&db_path))
        .await
        .unwrap();

    pools.vacuum_into_sqlite(&snap_path).await.unwrap();
    assert!(snap_path.is_file());
    assert!(std::fs::metadata(&snap_path).unwrap().len() > 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&snap_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "expected 0600 on VACUUM INTO snapshot, got {mode:04o}"
        );
    }

    // Snapshot must open cleanly as an independent SQLite database with the migrated schema.
    let snap_pools = DbPools::connect_and_migrate(&sqlite_url_for_path(&snap_path))
        .await
        .unwrap();
    snap_pools.close_gracefully().await;

    // Dangling symlink destination must be rejected.
    #[cfg(unix)]
    {
        let dangling = dir.path().join("dangling.sqlite");
        let missing_target = dir.path().join("nonexistent-target.sqlite");
        std::os::unix::fs::symlink(&missing_target, &dangling).unwrap();
        let err = pools.vacuum_into_sqlite(&dangling).await.unwrap_err();
        assert!(err.to_string().contains("symlink"));
        assert!(!missing_target.exists());
    }

    pools.close_gracefully().await;
}

#[test]
fn replace_postgres_url_database_preserves_authority_query_and_fragment() {
    assert_eq!(
        replace_postgres_url_database(
            "postgres://marquee:secret@127.0.0.1:5432/marquee_test?sslmode=disable",
            "marquee_test_srv_abc123def456"
        )
        .unwrap(),
        "postgres://marquee:secret@127.0.0.1:5432/marquee_test_srv_abc123def456?sslmode=disable"
    );
    assert_eq!(
        replace_postgres_url_database(
            "postgresql://user@localhost/postgres",
            "marquee_test_iso_0123456789ab"
        )
        .unwrap(),
        "postgresql://user@localhost/marquee_test_iso_0123456789ab"
    );
    assert_eq!(
        replace_postgres_url_database(
            "postgres://localhost:5432/db?a=1&b=2#frag",
            "marquee_test_x_1"
        )
        .unwrap(),
        "postgres://localhost:5432/marquee_test_x_1?a=1&b=2#frag"
    );
    assert_eq!(
        replace_postgres_url_database("postgres://localhost:5432", "marquee_test_x_2").unwrap(),
        "postgres://localhost:5432/marquee_test_x_2"
    );
    assert!(replace_postgres_url_database("sqlite:///tmp/a.db", "marquee_test_x_3").is_err());
    assert!(
        replace_postgres_url_database(
            "postgres://localhost:5432/db?dbname=other",
            "marquee_test_x_4"
        )
        .is_err()
    );
    assert_eq!(
        replace_postgres_url_database("POSTGRES://[::1]:5432/db/", "marquee_test_x_5").unwrap(),
        "POSTGRES://[::1]:5432/marquee_test_x_5"
    );
    assert!(validate_isolated_pg_test_db_name("marquee_test_srv_1234567890ab").is_ok());
    assert!(validate_isolated_pg_test_db_name("marquee_test_").is_err());
    assert!(validate_isolated_pg_test_db_name("postgres").is_err());
    assert!(validate_isolated_pg_test_db_name("marquee_test_BAD").is_err());
    assert!(validate_isolated_pg_test_db_name("marquee_test_a;DROP").is_err());
}
