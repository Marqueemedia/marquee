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
    "api_keys",
    "user_calendar_tokens",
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
    "notification_channels",
    "notification_channel_tags",
    "job_schedules",
    "jobs",
    "outbox_events",
    "http_metadata_cache",
    "media_requests",
    "media_request_seasons",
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

