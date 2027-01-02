//! Shared SQLite fixture helpers and canonical 87-table inventory for `schema_and_pools`.

use marquee_db::pools::DbPools;
use sea_orm::{ConnectionTrait, Statement};
use tempfile::TempDir;

pub(crate) const EXPECTED_TABLES: &[&str] = &[
    "users",
    "roles",
    "role_permissions",
    "user_roles",
    "user_permission_overrides",
    "user_identities",
    "sessions",
    "device_pairing_codes",
    "api_keys",
    "user_calendar_tokens",
    "user_push_devices",
    "user_push_preferences",
    "user_live_activities",
    "user_notifications",
    "settings",
    "audit_logs",
    "quality_definitions",
    "quality_profiles",
    "quality_profile_items",
    "custom_formats",
    "quality_profile_format_scores",
    "profile_sync_sources",
    "delay_profiles",
    "libraries",
    "root_folders",
    "virtual_libraries",
    "library_routing_rules",
    "library_routing_rule_tags",
    "library_routing_rule_genres",
    "library_routing_rule_profiles",
    "collections",
    "media_items",
    "collection_parts",
    "movie_details",
    "series_details",
    "media_external_ids",
    "media_aliases",
    "media_artwork",
    "media_ratings",
    "genres",
    "media_item_genres",
    "people",
    "media_item_credits",
    "seasons",
    "episodes",
    "anime_id_mappings",
    "version_targets",
    "version_target_episodes",
    "media_files",
    "media_file_episodes",
    "import_exclusions",
    "tags",
    "version_target_tags",
    "library_default_tags",
    "download_clients",
    "remote_path_mappings",
    "indexers",
    "release_profiles",
    "indexer_tags",
    "download_client_tags",
    "delay_profile_tags",
    "release_profile_tags",
    "tracked_downloads",
    "tracked_download_episodes",
    "active_download_claims",
    "pending_delayed_grabs",
    "pending_delayed_grab_episodes",
    "download_blocklist",
    "download_blocklist_episodes",
    "activity_history",
    "activity_history_episodes",
    "media_servers",
    "media_server_tags",
    "activity_monitors",
    "notification_channels",
    "notification_channel_tags",
    "job_schedules",
    "jobs",
    "outbox_events",
    "http_metadata_cache",
    "media_requests",
    "media_request_seasons",
    "media_issues",
    "media_issue_watchers",
    "media_issue_comments",
    "media_watch_state",
    "media_watch_sync_cursors",
    "retention_rules",
    "retention_candidates",
    "retention_history",
    "role_request_profile_grants",
    "user_request_profile_grants",
    "role_request_quotas",
    "user_request_quotas",
    "user_watchlist_items",
    "user_watchlist_links",
    "user_watchlist_preferences",
    "user_invites",
    "import_lists",
    "import_list_items",
    "import_list_managed_targets",
    "import_list_tags",
    "user_import_list_preferences",
    "subtitle_providers",
    "subtitle_profiles",
    "subtitle_profile_items",
    "subtitle_profile_assignments",
    "media_subtitles",
    "subtitle_history",
    "subtitle_blocklist",
];


pub(crate) async fn open_sqlite_temp() -> (TempDir, DbPools) {
    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("marquee_v2_test.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate temp sqlite");
    (dir, pools)
}


pub(crate) async fn assert_rejected_sql(pools: &DbPools, sql: &str, label: &str) {
    let backend = pools.read().conn().get_database_backend();
    let res = pools
        .write_tx(|tx| {
            let stmt = Statement::from_string(backend, sql.to_string());
            Box::pin(async move { tx.execute_raw(stmt).await })
        })
        .await;
    assert!(
        res.is_err(),
        "CHECK constraint must reject {label} on {:?}",
        pools.engine()
    );
}

/// Opens a single-connection SQLite handle with `foreign_keys = ON`, runs `Migrator::down(steps)`
/// followed by `Migrator::up(None)`, asserts `PRAGMA foreign_key_check` is empty, and verifies
/// every table in `preserved_tables` retained its exact expected row count (preventing silent
/// `ON DELETE CASCADE` wipes during SQLite table rebuilds).
pub(crate) async fn assert_sqlite_migration_down_up_preserves_tables(
    url: &str,
    steps: u32,
    preserved_tables: &[(&str, i64)],
) {
    use marquee_db::migration::{Migrator, MigratorTrait};
    use sea_orm::{
        DatabaseBackend, SqlxSqliteConnector,
        sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    };
    use std::str::FromStr;

    let opts = SqliteConnectOptions::from_str(url)
        .expect("parse sqlite url")
        .foreign_keys(true);
    let raw_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .expect("open single sqlite writer");
    let conn = SqlxSqliteConnector::from_sqlx_sqlite_pool(raw_pool);

    Migrator::down(&conn, Some(steps))
        .await
        .expect("Migrator::down must succeed cleanly with populated FK children");
    Migrator::up(&conn, None)
        .await
        .expect("Migrator::up re-apply must succeed cleanly");

    let fk_rows = conn
        .query_all_raw(Statement::from_string(
            DatabaseBackend::Sqlite,
            "PRAGMA foreign_key_check;".to_string(),
        ))
        .await
        .expect("run PRAGMA foreign_key_check");
    assert!(
        fk_rows.is_empty(),
        "expected zero FK violations after down({steps})/up roundtrip, found {fk_rows:?}"
    );

    for (table, expected_count) in preserved_tables {
        let rows = conn
            .query_all_raw(Statement::from_string(
                DatabaseBackend::Sqlite,
                format!("SELECT COUNT(*) AS cnt FROM {table};"),
            ))
            .await
            .unwrap_or_else(|e| panic!("count rows in {table}: {e}"));
        let actual: i64 = rows[0]
            .try_get("", "cnt")
            .unwrap_or_else(|e| panic!("read cnt for {table}: {e}"));
        assert_eq!(
            actual, *expected_count,
            "table '{table}' row count drifted across down({steps})/up roundtrip (expected {expected_count}, got {actual})"
        );
    }
}

