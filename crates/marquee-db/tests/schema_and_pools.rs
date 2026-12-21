use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use marquee_db::entities::{
    jobs, libraries, library_routing_rules, media_items, roles, root_folders, tags, version_targets,
};
use marquee_db::pools::DbPools;
use sea_orm::{ActiveModelTrait, ConnectionTrait, EntityTrait, PaginatorTrait, Set, Statement};
use tempfile::TempDir;

const EXPECTED_TABLES: &[&str] = &[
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
    "activity_history",
    "media_servers",
    "notification_channels",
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
    "import_list_tags",
];

async fn open_sqlite_temp() -> (TempDir, DbPools) {
    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join("marquee_v2_test.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate temp sqlite");
    (dir, pools)
}

async fn assert_schema_and_constraints(pools: &DbPools) {
    assert_eq!(EXPECTED_TABLES.len(), 82);
    let backend = pools.read().conn().get_database_backend();

    // 1. Verify every expected table exists.
    let list_sql = match pools.engine() {
        marquee_db::DbEngine::Sqlite => {
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name != 'seaql_migrations'"
        }
        marquee_db::DbEngine::Postgres => {
            "SELECT tablename AS name FROM pg_tables WHERE schemaname = current_schema() AND tablename != 'seaql_migrations'"
        }
    };
    let rows = pools
        .read()
        .conn()
        .query_all_raw(Statement::from_string(backend, list_sql))
        .await
        .expect("query table list");
    let actual: BTreeSet<String> = rows
        .into_iter()
        .map(|r| r.try_get_by_index::<String>(0).expect("table name string"))
        .collect();
    for expected in EXPECTED_TABLES {
        assert!(
            actual.contains(*expected),
            "missing table '{expected}' in migrated schema"
        );
    }

    // 2. Seed idempotency.
    marquee_db::seed::seed_defaults(pools)
        .await
        .expect("re-running seed_defaults must be idempotent");
    assert_eq!(roles::Entity::find().count(pools.read().conn()).await.unwrap(), 5);

    // 3. CHECK constraint rejects invalid enum values.
    let now = Utc::now().to_rfc3339();
    let bad_media_sql = format!(
        "INSERT INTO media_items (media_type, title, sort_title, status, created_at, updated_at) \
         VALUES ('bogus', 'Test', 'test', 'unknown', '{now}', '{now}')"
    );
    let check_err = pools
        .write_tx(|tx| {
            let sql = bad_media_sql.clone();
            Box::pin(async move { tx.execute_raw(Statement::from_string(backend, sql)).await })
        })
        .await;
    assert!(check_err.is_err(), "CHECK constraint must reject invalid media_type");

    // 4. Foreign key constraint rejects orphan root_folders.library_id.
    let bad_fk_sql = format!(
        "INSERT INTO root_folders (library_id, path, is_default, created_at) \
         VALUES (999999, '/nonexistent', false, '{now}')"
    );
    let fk_err = pools
        .write_tx(|tx| {
            let sql = bad_fk_sql.clone();
            Box::pin(async move { tx.execute_raw(Statement::from_string(backend, sql)).await })
        })
        .await;
    assert!(fk_err.is_err(), "FK constraint must reject orphan library_id");

    // 4b. ReadDb pool must enforce read-only access on both file-backed SQLite and PostgreSQL.
    let ro_write_sql = format!(
        "INSERT INTO tags (name, created_at) VALUES ('readonly-guard-check', '{now}')"
    );
    let ro_err = pools
        .read()
        .conn()
        .execute_raw(Statement::from_string(backend, ro_write_sql))
        .await;
    assert!(
        ro_err.is_err(),
        "ReadDb pool must reject accidental writes on {:?}",
        pools.engine()
    );

    // 5. Partial unique index idx_jobs_active_dedup enforces single active job per dedup_key,
    //    and allows a new job once the first job finishes.
    let now_fixed = Utc::now().fixed_offset();
    let first_job = pools
        .write_tx(|tx| {
            Box::pin(async move {
                jobs::ActiveModel {
                    kind: Set("library_scan".to_string()),
                    queue_class: Set("disk_io".to_string()),
                    dedup_key: Set(Some("scan:lib:1".to_string())),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set("queued".to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(0),
                    max_attempts: Set(1),
                    run_after: Set(now_fixed),
                    leased_until: Set(None),
                    created_by_user_id: Set(None),
                    created_at: Set(now_fixed),
                    started_at: Set(None),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .expect("insert first dedup job");

    let dup_job = pools
        .write_tx(|tx| {
            Box::pin(async move {
                jobs::ActiveModel {
                    kind: Set("library_scan".to_string()),
                    queue_class: Set("disk_io".to_string()),
                    dedup_key: Set(Some("scan:lib:1".to_string())),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set("running".to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(0),
                    max_attempts: Set(1),
                    run_after: Set(now_fixed),
                    leased_until: Set(None),
                    created_by_user_id: Set(None),
                    created_at: Set(now_fixed),
                    started_at: Set(None),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(
        dup_job.is_err(),
        "idx_jobs_active_dedup must reject concurrent active job with same dedup_key"
    );

    // Finish first job -> inserting same dedup_key must now succeed.
    pools
        .write_tx(|tx| {
            let job = first_job.clone();
            Box::pin(async move {
                let mut active: jobs::ActiveModel = job.into();
                active.state = Set("succeeded".to_string());
                active.finished_at = Set(Some(now_fixed));
                active.update(tx).await
            })
        })
        .await
        .expect("mark first job succeeded");

    let second_job = pools
        .write_tx(|tx| {
            Box::pin(async move {
                jobs::ActiveModel {
                    kind: Set("library_scan".to_string()),
                    queue_class: Set("disk_io".to_string()),
                    dedup_key: Set(Some("scan:lib:1".to_string())),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set("queued".to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(0),
                    max_attempts: Set(1),
                    run_after: Set(now_fixed),
                    leased_until: Set(None),
                    created_by_user_id: Set(None),
                    created_at: Set(now_fixed),
                    started_at: Set(None),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(
        second_job.is_ok(),
        "idx_jobs_active_dedup must allow new job once prior job succeeded"
    );

    // 6. Concurrent R/W pool stress test: 20 writers + 20 readers in parallel.
    let mut handles = Vec::new();
    for i in 0..20 {
        let p = pools.clone();
        handles.push(tokio::spawn(async move {
            p.write_tx(|tx| {
                Box::pin(async move {
                    tags::ActiveModel {
                        name: Set(format!("stress-tag-{i}")),
                        created_at: Set(Utc::now().fixed_offset()),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                })
            })
            .await
            .expect("concurrent tag write must succeed without SQLITE_BUSY");
        }));

        let p_read = pools.clone();
        handles.push(tokio::spawn(async move {
            p_read.health_check().await.expect("concurrent read succeeds");
        }));
    }
    for h in handles {
        h.await.expect("task join");
    }
    assert_eq!(tags::Entity::find().count(pools.read().conn()).await.unwrap(), 20);

    // 7. Routing rules constraints, ON DELETE SET NULL on version_targets.routed_by_rule_id,
    //    and ON DELETE CASCADE when deleting a library + root folder.
    let (lib_id, rf_id, item_id, rule_id, vt_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("4K Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("library_default".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
                    monitor_on_scan: Set(true),
                    enabled: Set(true),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/mnt/media/4kmovies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rule = library_routing_rules::ActiveModel {
                    name: Set("Route 4K".to_string()),
                    priority: Set(10),
                    enabled: Set(true),
                    media_type: Set("movie".to_string()),
                    target_library_id: Set(lib.id),
                    target_root_folder_id: Set(rf.id),
                    default_label: Set(Some("4K".to_string())),
                    conditions_json: Set("{}".to_string()),
                    relocate_on_import: Set(true),
                    auto_move_on_retag: Set(false),
                    import_conflict_policy: Set("warn_keep_current".to_string()),
                    apply_to_unified_arr: Set(false),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("4K".to_string()),
                    folder_path: Set("Dune (2021)".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("auto".to_string()),
                    routed_by_rule_id: Set(Some(rule.id)),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, rf.id, item.id, rule.id, vt.id))
            })
        })
        .await
        .expect("insert routing rule and version target");

    // Invalid routing_mode must be rejected by CHECK constraint.
    let bad_mode_sql = format!(
        "UPDATE version_targets SET routing_mode = 'invalid' WHERE id = {vt_id}"
    );
    let bad_mode = pools
        .write_tx(|tx| {
            let sql = bad_mode_sql.clone();
            Box::pin(async move { tx.execute_raw(Statement::from_string(backend, sql)).await })
        })
        .await;
    assert!(
        bad_mode.is_err(),
        "CHECK constraint must reject invalid version_targets.routing_mode"
    );

    // Invalid import_conflict_policy must be rejected by CHECK constraint.
    let bad_policy_sql = format!(
        "UPDATE library_routing_rules SET import_conflict_policy = 'bogus' WHERE id = {rule_id}"
    );
    let bad_policy = pools
        .write_tx(|tx| {
            let sql = bad_policy_sql.clone();
            Box::pin(async move { tx.execute_raw(Statement::from_string(backend, sql)).await })
        })
        .await;
    assert!(
        bad_policy.is_err(),
        "CHECK constraint must reject invalid import_conflict_policy"
    );

    // Deleting the rule must SET NULL on version_targets.routed_by_rule_id.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                library_routing_rules::Entity::delete_by_id(rule_id)
                    .exec(tx)
                    .await
            })
        })
        .await
        .expect("delete routing rule");
    let reloaded_vt = version_targets::Entity::find_by_id(vt_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("version target still exists");
    assert_eq!(reloaded_vt.routed_by_rule_id, None);
    assert_eq!(reloaded_vt.routing_mode, "auto");

    // Deleting the library directly while a version_target references it MUST fail on BOTH
    // SQLite and PostgreSQL (fk_vt_library ON DELETE RESTRICT prevents silent metadata wipes).
    let raw_lib_del = pools
        .write_tx(|tx| {
            Box::pin(async move { libraries::Entity::delete_by_id(lib_id).exec(tx).await })
        })
        .await;
    assert!(
        raw_lib_del.is_err(),
        "fk_vt_library ON DELETE RESTRICT must reject raw library delete while targets exist on {:?}",
        pools.engine()
    );

    // Re-create a rule, delete the version target (to clear RESTRICT on libraries),
    // then delete the library — CASCADE must cleanly delete both root_folders and library_routing_rules
    // without a CASCADE + RESTRICT diamond failure.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                library_routing_rules::ActiveModel {
                    name: Set("Route 4K Cascade".to_string()),
                    priority: Set(20),
                    enabled: Set(true),
                    media_type: Set("movie".to_string()),
                    target_library_id: Set(lib_id),
                    target_root_folder_id: Set(rf_id),
                    default_label: Set(None),
                    conditions_json: Set("{}".to_string()),
                    relocate_on_import: Set(false),
                    auto_move_on_retag: Set(false),
                    import_conflict_policy: Set("warn_keep_current".to_string()),
                    apply_to_unified_arr: Set(false),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                version_targets::Entity::delete_by_id(vt_id).exec(tx).await?;
                media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                libraries::Entity::delete_by_id(lib_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("deleting library must cleanly cascade to root_folders and library_routing_rules");
    assert_eq!(
        library_routing_rules::Entity::find()
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );

    assert_wave4_check_constraints_parity(pools).await;
    assert_requests_and_watchlist_constraints_parity(pools).await;

    // Clean up test rows so repeated runs against a persistent PostgreSQL database remain idempotent.
    pools
        .write_tx(|tx| {
            use sea_orm::{ColumnTrait, QueryFilter};
            Box::pin(async move {
                jobs::Entity::delete_many()
                    .filter(jobs::Column::DedupKey.eq("scan:lib:1"))
                    .exec(tx)
                    .await?;
                tags::Entity::delete_many()
                    .filter(tags::Column::Name.starts_with("stress-tag-"))
                    .exec(tx)
                    .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("cleanup test rows");
}

#[tokio::test]
async fn sqlite_rw_pool_schema_constraints_and_concurrency() {
    let (_dir, pools) = open_sqlite_temp().await;
    assert_eq!(pools.engine(), marquee_db::DbEngine::Sqlite);
    assert_schema_and_constraints(&pools).await;
}

#[tokio::test]
async fn postgres_parity_when_configured() {
    let pg_url = match std::env::var("TEST_POSTGRES_URL") {
        Ok(u) if !u.trim().is_empty() => u,
        _ => {
            assert!(
                std::env::var("REQUIRE_POSTGRES_PARITY")
                    .ok()
                    .is_none_or(|v| v != "true" && v != "1"),
                "REQUIRE_POSTGRES_PARITY is set, but TEST_POSTGRES_URL is missing"
            );
            return;
        }
    };
    let pools = DbPools::connect_and_migrate(&pg_url)
        .await
        .expect("connect and migrate postgres");
    assert_eq!(pools.engine(), marquee_db::DbEngine::Postgres);
    assert_schema_and_constraints(&pools).await;

    // Cross-engine structural schema introspection parity (SQLite vs PostgreSQL).
    let (_dir, sqlite_pools) = open_sqlite_temp().await;
    let sqlite_schema = introspect_schema(&sqlite_pools).await;
    let pg_schema = introspect_schema(&pools).await;
    assert_schemas_equal(&sqlite_schema, &pg_schema);
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct IndexSpec {
    unique: bool,
    columns: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ForeignKeySpec {
    from_columns: Vec<String>,
    ref_table: String,
    to_columns: Vec<String>,
    on_delete: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TableSchema {
    columns: BTreeMap<String, bool>,
    indexes: BTreeSet<IndexSpec>,
    foreign_keys: BTreeSet<ForeignKeySpec>,
}

async fn introspect_schema(pools: &DbPools) -> BTreeMap<String, TableSchema> {
    let backend = pools.read().conn().get_database_backend();
    let conn = pools.read().conn();
    let mut tables = BTreeMap::new();

    match pools.engine() {
        marquee_db::DbEngine::Sqlite => {
            let tbl_rows = conn
                .query_all_raw(Statement::from_string(
                    backend,
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' AND name != 'seaql_migrations' ORDER BY name",
                ))
                .await
                .expect("sqlite tables");
            for row in tbl_rows {
                let table: String = row.try_get_by_index(0).unwrap();

                let mut columns = BTreeMap::new();
                let col_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        format!("PRAGMA table_info(\"{table}\")"),
                    ))
                    .await
                    .expect("sqlite table_info");
                for c in col_rows {
                    let name: String = c.try_get_by_index(1).unwrap();
                    let notnull: i32 = c.try_get_by_index(3).unwrap();
                    let pk: i32 = c.try_get_by_index(5).unwrap();
                    columns.insert(name, notnull != 0 || pk > 0);
                }

                let mut indexes = BTreeSet::new();
                let idx_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        format!("PRAGMA index_list(\"{table}\")"),
                    ))
                    .await
                    .expect("sqlite index_list");
                for idx in idx_rows {
                    let idx_name: String = idx.try_get_by_index(1).unwrap();
                    let unique: i32 = idx.try_get_by_index(2).unwrap();
                    let origin: String = idx.try_get_by_index(3).unwrap();
                    if origin == "pk" {
                        continue;
                    }
                    let info_rows = conn
                        .query_all_raw(Statement::from_string(
                            backend,
                            format!("PRAGMA index_info(\"{idx_name}\")"),
                        ))
                        .await
                        .expect("sqlite index_info");
                    let mut cols = Vec::new();
                    for ic in info_rows {
                        let col_name: Option<String> = ic.try_get_by_index(2).unwrap();
                        cols.push(col_name.unwrap_or_else(|| "<expr>".to_string()));
                    }
                    if !cols.is_empty() {
                        indexes.insert(IndexSpec {
                            unique: unique != 0,
                            columns: cols,
                        });
                    }
                }

                type FkColPair = (i32, String, String);
                type FkGroupMap = BTreeMap<i32, (String, String, Vec<FkColPair>)>;
                let mut fk_groups: FkGroupMap = BTreeMap::new();
                let fk_rows = conn
                    .query_all_raw(Statement::from_string(
                        backend,
                        format!("PRAGMA foreign_key_list(\"{table}\")"),
                    ))
                    .await
                    .expect("sqlite foreign_key_list");
                for fk in fk_rows {
                    let id: i32 = fk.try_get_by_index(0).unwrap();
                    let seq: i32 = fk.try_get_by_index(1).unwrap();
                    let ref_table: String = fk.try_get_by_index(2).unwrap();
                    let from_col: String = fk.try_get_by_index(3).unwrap();
                    let to_col: String = fk.try_get_by_index(4).unwrap();
                    let on_delete: String = fk.try_get_by_index(6).unwrap();
                    fk_groups
                        .entry(id)
                        .or_insert_with(|| (ref_table, on_delete.to_ascii_uppercase(), Vec::new()))
                        .2
                        .push((seq, from_col, to_col));
                }
                let mut foreign_keys = BTreeSet::new();
                for (_id, (ref_table, on_delete, mut pairs)) in fk_groups {
                    pairs.sort_by_key(|(seq, _, _)| *seq);
                    let from_columns = pairs.iter().map(|(_, f, _)| f.clone()).collect();
                    let to_columns = pairs.iter().map(|(_, _, t)| t.clone()).collect();
                    foreign_keys.insert(ForeignKeySpec {
                        from_columns,
                        ref_table,
                        to_columns,
                        on_delete,
                    });
                }

                tables.insert(
                    table,
                    TableSchema {
                        columns,
                        indexes,
                        foreign_keys,
                    },
                );
            }
        }
        marquee_db::DbEngine::Postgres => {
            let tbl_rows = conn
                .query_all_raw(Statement::from_string(
                    backend,
                    "SELECT tablename FROM pg_tables WHERE schemaname = current_schema() AND tablename != 'seaql_migrations' ORDER BY tablename",
                ))
                .await
                .expect("pg tables");
            for row in tbl_rows {
                let table: String = row.try_get_by_index(0).unwrap();

                let mut columns = BTreeMap::new();
                let col_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT column_name, (is_nullable = 'NO') AS not_null FROM information_schema.columns WHERE table_schema = current_schema() AND table_name = $1 ORDER BY ordinal_position",
                        [table.clone().into()],
                    ))
                    .await
                    .expect("pg columns");
                for c in col_rows {
                    let name: String = c.try_get_by_index(0).unwrap();
                    let not_null: bool = c.try_get_by_index(1).unwrap();
                    columns.insert(name, not_null);
                }

                let mut indexes = BTreeSet::new();
                let idx_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT ic.relname, i.indisunique, \
                         COALESCE((SELECT string_agg(COALESCE(a.attname, '<expr>'), ',' ORDER BY k.ord) \
                                   FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord) \
                                   LEFT JOIN pg_attribute a ON a.attrelid = tc.oid AND a.attnum = k.attnum \
                                   WHERE k.ord <= i.indnkeyatts), '') AS cols \
                         FROM pg_index i \
                         JOIN pg_class ic ON ic.oid = i.indexrelid \
                         JOIN pg_class tc ON tc.oid = i.indrelid \
                         JOIN pg_namespace n ON n.oid = tc.relnamespace \
                         WHERE n.nspname = current_schema() AND tc.relname = $1 AND NOT i.indisprimary",
                        [table.clone().into()],
                    ))
                    .await
                    .expect("pg indexes");
                for idx in idx_rows {
                    let unique: bool = idx.try_get_by_index(1).unwrap();
                    let cols_csv: String = idx.try_get_by_index(2).unwrap();
                    let cols: Vec<String> = cols_csv
                        .split(',')
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    if !cols.is_empty() {
                        indexes.insert(IndexSpec {
                            unique,
                            columns: cols,
                        });
                    }
                }

                let mut foreign_keys = BTreeSet::new();
                let fk_rows = conn
                    .query_all_raw(Statement::from_sql_and_values(
                        backend,
                        "SELECT rt.relname AS ref_table, c.confdeltype::text AS del_type, \
                         (SELECT string_agg(a.attname, ',' ORDER BY u.ord) \
                          FROM unnest(c.conkey) WITH ORDINALITY AS u(attnum, ord) \
                          JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = u.attnum) AS from_cols, \
                         (SELECT string_agg(a.attname, ',' ORDER BY u.ord) \
                          FROM unnest(c.confkey) WITH ORDINALITY AS u(attnum, ord) \
                          JOIN pg_attribute a ON a.attrelid = rt.oid AND a.attnum = u.attnum) AS to_cols \
                         FROM pg_constraint c \
                         JOIN pg_class t ON t.oid = c.conrelid \
                         JOIN pg_class rt ON rt.oid = c.confrelid \
                         JOIN pg_namespace n ON n.oid = t.relnamespace \
                         WHERE c.contype = 'f' AND n.nspname = current_schema() AND t.relname = $1",
                        [table.clone().into()],
                    ))
                    .await
                    .expect("pg fks");
                for fk in fk_rows {
                    let ref_table: String = fk.try_get_by_index(0).unwrap();
                    let del_code: String = fk.try_get_by_index(1).unwrap();
                    let from_csv: String = fk.try_get_by_index(2).unwrap();
                    let to_csv: String = fk.try_get_by_index(3).unwrap();
                    let on_delete = match del_code.as_str() {
                        "a" => "NO ACTION",
                        "r" => "RESTRICT",
                        "c" => "CASCADE",
                        "n" => "SET NULL",
                        "d" => "SET DEFAULT",
                        other => other,
                    }
                    .to_string();
                    foreign_keys.insert(ForeignKeySpec {
                        from_columns: from_csv.split(',').map(str::to_string).collect(),
                        ref_table,
                        to_columns: to_csv.split(',').map(str::to_string).collect(),
                        on_delete,
                    });
                }

                tables.insert(
                    table,
                    TableSchema {
                        columns,
                        indexes,
                        foreign_keys,
                    },
                );
            }
        }
    }

    tables
}

fn assert_schemas_equal(
    sqlite: &BTreeMap<String, TableSchema>,
    postgres: &BTreeMap<String, TableSchema>,
) {
    let sqlite_names: BTreeSet<&String> = sqlite.keys().collect();
    let pg_names: BTreeSet<&String> = postgres.keys().collect();
    assert_eq!(
        sqlite_names, pg_names,
        "SQLite and PostgreSQL table sets must match exactly"
    );
    for (table, s_tbl) in sqlite {
        let p_tbl = &postgres[table];
        assert_eq!(
            s_tbl.columns, p_tbl.columns,
            "Column/nullability mismatch on table '{table}' (SQLite vs Postgres)"
        );
        assert_eq!(
            s_tbl.indexes, p_tbl.indexes,
            "Index/unique-index mismatch on table '{table}' (SQLite vs Postgres)"
        );
        assert_eq!(
            s_tbl.foreign_keys, p_tbl.foreign_keys,
            "Foreign key / ON DELETE mismatch on table '{table}' (SQLite vs Postgres)"
        );
    }
}

#[tokio::test]
async fn sqlite_schema_introspection_verifies_critical_rebuilt_indexes_and_fks() {
    let (_dir, pools) = open_sqlite_temp().await;
    let schema = introspect_schema(&pools).await;
    assert_eq!(schema.len(), EXPECTED_TABLES.len());

    // Guard against silent index/FK loss on SQLite-rebuilt tables (m0016..m0020).
    let mr = &schema["media_requests"];
    assert!(
        mr.indexes
            .contains(&IndexSpec {
                unique: false,
                columns: vec!["version_target_id".to_string()],
            }),
        "media_requests must preserve idx_media_requests_target after SQLite rebuilds"
    );
    let ms = &schema["media_servers"];
    assert!(
        ms.columns.contains_key("machine_id"),
        "media_servers must expose machine_id"
    );
    assert!(
        ms.indexes
            .contains(&IndexSpec {
                unique: true,
                columns: vec!["name".to_string()],
            }),
        "media_servers must preserve unique index on name after m0020 SQLite rebuild"
    );
    let ui = &schema["user_identities"];
    assert!(
        ui.columns.contains_key("provider_issuer"),
        "user_identities must expose provider_issuer"
    );
    assert!(
        ui.indexes.contains(&IndexSpec {
            unique: true,
            columns: vec![
                "provider".to_string(),
                "provider_issuer".to_string(),
                "provider_subject".to_string(),
            ],
        }),
        "user_identities must preserve issuer-scoped unique index"
    );
}

#[tokio::test]
async fn seed_preserves_revoked_moderator_permissions_across_restart() {
    use marquee_db::entities::role_permissions;
    use sea_orm::{ColumnTrait, QueryFilter};

    let (_dir, pools) = open_sqlite_temp().await;
    let mod_role = roles::Entity::find()
        .filter(roles::Column::Name.eq("Moderator"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("Moderator role seeded");

    pools
        .write_tx(|tx| {
            let role_id = mod_role.id;
            Box::pin(async move {
                role_permissions::Entity::delete_many()
                    .filter(role_permissions::Column::RoleId.eq(role_id))
                    .filter(role_permissions::Column::Permission.eq("system.audit"))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();

    // Re-running seed_defaults (simulating server restart) must NOT re-grant revoked perms.
    marquee_db::seed::seed_defaults(&pools).await.unwrap();

    let still_absent = role_permissions::Entity::find()
        .filter(role_permissions::Column::RoleId.eq(mod_role.id))
        .filter(role_permissions::Column::Permission.eq("system.audit"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .is_none();
    assert!(still_absent, "revoked Moderator permission must stay revoked");
}

#[tokio::test]
async fn atomic_rollup_evaluates_movies_multi_episode_files_groups_and_upgrades() {
    use marquee_db::entities::{
        episodes, libraries, media_file_episodes, media_files, media_items, quality_profiles,
        root_folders, seasons, version_target_episodes, version_targets,
    };
    use marquee_db::rollups::recompute_target_rollups;
    use marquee_domain::quality::{QualityProfile, QualityTierConfig};
    use marquee_domain::{QualityProfileId, VersionTargetId};

    let (_dir, pools) = open_sqlite_temp().await;
    let now = Utc::now().fixed_offset();

    let mut group_profile = QualityProfile {
        id: QualityProfileId::new(1),
        name: "WEB Group 1080p".to_string(),
        media_type: "any".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEB 1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 100,
        min_upgrade_increment: 1,
        qualities: vec![
            QualityTierConfig {
                name: "Bluray-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            },
            QualityTierConfig {
                name: "WEBDL-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: Some("WEB 1080p".to_string()),
            },
            QualityTierConfig {
                name: "WEBRip-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: Some("WEB 1080p".to_string()),
            },
            QualityTierConfig {
                name: "WEBDL-720p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            },
        ],
        format_scores: std::collections::BTreeMap::from([(
            marquee_domain::CustomFormatId::new(1),
            100,
        )]),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };

    let (movie_target_id, series_target_id, ep1_id, ep2_id, series_file_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::ActiveModel {
                    name: Set("WEB Group 1080p".to_string()),
                    media_type: Set("any".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEB 1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(100),
                    min_upgrade_increment: Set(1),
                    simple_config_json: Set(None),
                    source: Set("custom".to_string()),
                    external_id: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let mov_lib = libraries::ActiveModel {
                    name: Set("Movies".to_string()),
                    media_type: Set("movie".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
                    scan_quality_profile_mode: Set("none".to_string()),
                    scan_quality_profile_id: Set(None),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(false),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let mov_rf = root_folders::ActiveModel {
                    library_id: Set(mov_lib.id),
                    path: Set("/media/movies".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let ser_lib = libraries::ActiveModel {
                    name: Set("Series".to_string()),
                    media_type: Set("series".to_string()),
                    default_quality_profile_id: Set(Some(qp.id)),
                    scan_quality_profile_mode: Set("none".to_string()),
                    scan_quality_profile_id: Set(None),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
                    monitor_on_scan: Set(false),
                    enabled: Set(true),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ser_rf = root_folders::ActiveModel {
                    library_id: Set(ser_lib.id),
                    path: Set("/media/tv".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let movie_item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Dune".to_string()),
                    sort_title: Set("dune".to_string()),
                    year: Set(Some(2021)),
                    overview: Set(None),
                    status: Set("released".to_string()),
                    poster_url: Set(None),
                    backdrop_url: Set(None),
                    runtime_mins: Set(Some(155)),
                    content_rating: Set(None),
                    original_language: Set(Some("en".to_string())),
                    collection_id: Set(None),
                    last_metadata_sync_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let movie_vt = version_targets::ActiveModel {
                    media_item_id: Set(movie_item.id),
                    library_id: Set(mov_lib.id),
                    root_folder_id: Set(mov_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/movies/Dune (2021)".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    edition: Set(None),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(0),
                    total_size_bytes: Set(0),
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

                media_files::ActiveModel {
                    version_target_id: Set(movie_vt.id),
                    relative_path: Set("Dune.2021.720p.WEB-DL.mkv".to_string()),
                    size_bytes: Set(2_000_000_000),
                    part_number: Set(None),
                    resolution: Set(Some("720p".to_string())),
                    video_codec: Set(Some("h264".to_string())),
                    hdr_format: Set(None),
                    audio_codec: Set(Some("eac3".to_string())),
                    audio_channels: Set(Some("5.1".to_string())),
                    audio_languages: Set(Some("eng".to_string())),
                    subtitle_languages: Set(None),
                    release_group: Set(Some("GRP".to_string())),
                    quality_source: Set(Some("WEB-DL".to_string())),
                    quality_tier: Set(Some("WEBDL-720p".to_string())),
                    custom_format_score: Set(Some(50)),
                    edition: Set(None),
                    original_filename: Set(Some("Dune.2021.720p.WEB-DL.mkv".to_string())),
                    media_info_json: Set(None),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let series_item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Andor".to_string()),
                    sort_title: Set("andor".to_string()),
                    year: Set(Some(2022)),
                    overview: Set(None),
                    status: Set("continuing".to_string()),
                    poster_url: Set(None),
                    backdrop_url: Set(None),
                    runtime_mins: Set(Some(45)),
                    content_rating: Set(None),
                    original_language: Set(Some("en".to_string())),
                    collection_id: Set(None),
                    last_metadata_sync_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let season = seasons::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_number: Set(1),
                    name: Set(Some("Season 1".to_string())),
                    overview: Set(None),
                    poster_url: Set(None),
                    air_date: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    absolute_number: Set(None),
                    scene_season_number: Set(None),
                    scene_episode_number: Set(None),
                    scene_absolute_number: Set(None),
                    title: Set(Some("Kassa".to_string())),
                    overview: Set(None),
                    air_date: Set(Some("2022-09-21".to_string())),
                    air_timestamp: Set(None),
                    runtime_mins: Set(Some(42)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(series_item.id),
                    season_id: Set(season.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    absolute_number: Set(None),
                    scene_season_number: Set(None),
                    scene_episode_number: Set(None),
                    scene_absolute_number: Set(None),
                    title: Set(Some("That Would Be Me".to_string())),
                    overview: Set(None),
                    air_date: Set(Some("2022-09-21".to_string())),
                    air_timestamp: Set(None),
                    runtime_mins: Set(Some(38)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                let series_vt = version_targets::ActiveModel {
                    media_item_id: Set(series_item.id),
                    library_id: Set(ser_lib.id),
                    root_folder_id: Set(ser_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/tv/Andor".to_string()),
                    quality_profile_id: Set(Some(qp.id)),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    edition: Set(None),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    file_count: Set(0),
                    total_size_bytes: Set(0),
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

                for eid in [ep1.id, ep2.id] {
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(series_vt.id),
                        episode_id: Set(eid),
                        monitored: Set(true),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }

                // Multi-episode WEBRip-1080p file sharing group rank "WEB 1080p" with score 50 < 100 cutoff
                let sf = media_files::ActiveModel {
                    version_target_id: Set(series_vt.id),
                    relative_path: Set("Season 01/Andor.S01E01-E02.1080p.WEBRip.DV.mkv".to_string()),
                    size_bytes: Set(3_500_000_000),
                    part_number: Set(None),
                    resolution: Set(Some("1080p".to_string())),
                    video_codec: Set(Some("hevc".to_string())),
                    hdr_format: Set(Some("DV".to_string())),
                    audio_codec: Set(Some("eac3".to_string())),
                    audio_channels: Set(Some("5.1".to_string())),
                    audio_languages: Set(Some("eng".to_string())),
                    subtitle_languages: Set(None),
                    release_group: Set(Some("GRP".to_string())),
                    quality_source: Set(Some("WEBRip".to_string())),
                    quality_tier: Set(Some("WEBRip-1080p".to_string())),
                    custom_format_score: Set(Some(50)),
                    edition: Set(None),
                    original_filename: Set(Some("Andor.S01E01-E02.1080p.WEBRip.DV.mkv".to_string())),
                    media_info_json: Set(None),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for eid in [ep1.id, ep2.id] {
                    media_file_episodes::ActiveModel {
                        media_file_id: Set(sf.id),
                        episode_id: Set(eid),
                    }
                    .insert(tx)
                    .await?;
                }

                Ok::<_, sea_orm::DbErr>((movie_vt.id, series_vt.id, ep1.id, ep2.id, sf.id))
            })
        })
        .await
        .unwrap();

    // 1. Movie below cutoff (720p < WEB 1080p), upgrade_allowed = true => cutoff_met = false
    let snap_mov = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(movie_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_mov.file_count, 1);
    assert_eq!(snap_mov.missing_monitored_count, 0);
    assert_eq!(snap_mov.best_resolution.as_deref(), Some("720p"));
    assert!(!snap_mov.cutoff_met);

    // upgrade_allowed = false => any allowed quality satisfies cutoff_met
    group_profile.upgrade_allowed = false;
    let snap_mov_no_up = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(movie_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_mov_no_up.cutoff_met);
    group_profile.upgrade_allowed = true;

    // 2. Multi-episode S01E01-E02 covers both episodes, shares group rank "WEB 1080p", score 50 < 100
    let snap_ser1 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_ser1.file_count, 1);
    assert_eq!(snap_ser1.monitored_episode_count, 2);
    assert_eq!(snap_ser1.available_episode_count, 2);
    assert_eq!(snap_ser1.missing_monitored_count, 0);
    assert_eq!(snap_ser1.best_resolution.as_deref(), Some("1080p"));
    assert_eq!(snap_ser1.best_hdr.as_deref(), Some("DV"));
    assert!(!snap_ser1.cutoff_met);

    // 3. Upgrade score to 120 >= 100 -> both version_target_episodes and target flip cutoff_met = true
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let f = media_files::Entity::find_by_id(series_file_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut active: media_files::ActiveModel = f.into();
                active.custom_format_score = Set(Some(120));
                active.update(tx).await
            })
        })
        .await
        .unwrap();

    let snap_ser2 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_ser2.cutoff_met);

    for eid in [ep1_id, ep2_id] {
        let vte = version_target_episodes::Entity::find_by_id((series_target_id, eid))
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(vte.has_file);
        assert!(vte.cutoff_met);
    }

    // 3b. Unaired (future air_date) and TBA (null air_date) monitored episodes must NOT
    //     count as missing or force cutoff_met = false.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                let ep1_row = episodes::Entity::find_by_id(ep1_id)
                    .one(tx)
                    .await?
                    .unwrap();
                for (ep_num, air_date) in [(3, Some("2099-01-01".to_string())), (4, None)] {
                    let ep = episodes::ActiveModel {
                        media_item_id: Set(ep1_row.media_item_id),
                        season_id: Set(ep1_row.season_id),
                        season_number: Set(1),
                        episode_number: Set(ep_num),
                        title: Set(Some(format!("Upcoming Ep {ep_num}"))),
                        air_date: Set(air_date),
                        air_timestamp: Set(None),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(series_target_id),
                        episode_id: Set(ep.id),
                        monitored: Set(true),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let snap_ser3 = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_ser3.monitored_episode_count, 4);
    assert_eq!(snap_ser3.available_episode_count, 2);
    assert_eq!(snap_ser3.missing_monitored_count, 0);
    assert!(snap_ser3.cutoff_met);

    // 4. Higher tier (Bluray-1080p < WEB 1080p cutoff) MUST still satisfy cutoff_format_score,
    //    and "DV HDR10+" outranks "HDR10+".
    use sea_orm::{ColumnTrait, QueryFilter};
    let (hdr_target_id, hdr_file_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::Entity::find()
                    .filter(quality_profiles::Column::Name.eq("WEB Group 1080p"))
                    .one(tx)
                    .await?
                    .unwrap();
                let lib = libraries::Entity::find()
                    .filter(libraries::Column::Name.eq("Movies"))
                    .one(tx)
                    .await?
                    .unwrap();
                let rf = root_folders::Entity::find()
                    .filter(root_folders::Column::LibraryId.eq(lib.id))
                    .one(tx)
                    .await?
                    .unwrap();
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("HDR & Higher Tier Test".to_string()),
                    sort_title: Set("hdr higher tier test".to_string()),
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
                    label: Set("Default".to_string()),
                    folder_path: Set("/media/movies/HDR & Higher Tier Test (2025)".to_string()),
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
                let file_a = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Movie.Bluray-1080p.HDR10+.mkv".to_string()),
                    size_bytes: Set(4_000_000),
                    quality_tier: Set(Some("Bluray-1080p".to_string())),
                    resolution: Set(Some("1080p".to_string())),
                    hdr_format: Set(Some("HDR10+".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let _file_b = media_files::ActiveModel {
                    version_target_id: Set(target.id),
                    relative_path: Set("Movie.WEBDL-1080p.DV.HDR10+.mkv".to_string()),
                    size_bytes: Set(3_000_000),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    resolution: Set(Some("1080p".to_string())),
                    hdr_format: Set(Some("DV HDR10+".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((target.id, file_a.id))
            })
        })
        .await
        .unwrap();

    let snap_hdr = pools
        .write_tx(|tx| {
            let prof = group_profile.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(hdr_target_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap_hdr.best_hdr.as_deref(), Some("DV HDR10+"));
    assert!(
        !snap_hdr.cutoff_met,
        "Bluray-1080p with CF score 0 < cutoff_format_score 100 must NOT satisfy cutoff"
    );

    // 5. Rescoring stale media_files.custom_format_score + loading profile in tx
    let snap_rescored = pools
        .write_tx(|tx| {
            let mut prof = group_profile.clone();
            prof.qualities.iter_mut().for_each(|q| q.allowed = true);
            Box::pin(async move {
                let cf = marquee_domain::quality::CustomFormat {
                    id: marquee_domain::CustomFormatId::new(1),
                    name: "Bluray Bonus".to_string(),
                    description: None,
                    category: "Misc".to_string(),
                    include_when_renaming: false,
                    conditions: vec![marquee_domain::quality::FormatCondition {
                        name: "Bluray".to_string(),
                        condition_type: "release_title".to_string(),
                        pattern: "Bluray".to_string(),
                        negate: false,
                        required: true,
                    }],
                    source: "custom".to_string(),
                    external_id: None,
                };
                let rs = marquee_domain::quality::CompiledRuleset::from_custom_formats(&[cf]);
                marquee_db::rollups::recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(hdr_target_id),
                    Some(&prof),
                    Some(&rs),
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(snap_rescored.cutoff_met);
    let updated_file = media_files::Entity::find_by_id(hdr_file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated_file.custom_format_score, Some(100));

    // Verify seeded job_schedules contains process_delayed_grabs
    let delayed_sched = marquee_db::entities::job_schedules::Entity::find()
        .filter(marquee_db::entities::job_schedules::Column::TaskKey.eq("process_delayed_grabs"))
        .one(pools.read().conn())
        .await
        .unwrap();
    assert!(delayed_sched.is_some());
}

#[tokio::test]
async fn simple_profile_stage_groups_seeded_and_backfilled_with_rollup_recompute() {
    use marquee_db::entities::{
        libraries, media_files, media_items, quality_profile_items, quality_profiles, root_folders,
        settings, version_targets,
    };
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};

    let (_dir, pools) = open_sqlite_temp().await;

    // 1. Seeded Simple profile "Watch ASAP (Movies)" has WEB 1080p group on WEBDL-1080p & WEBRip-1080p.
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

    // 2. Simulate a pre-upgrade DB: clear group_name on Watch ASAP, disallow WEBRip-1080p
    //    while keeping WEBDL-1080p allowed, clear backfill sentinel, and attach a movie target
    //    with a 1080p WEBRip file carrying a stale negative custom_format_score and cutoff_met = false.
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

    // 3. Running seed_defaults backfills stage groups and flips target cutoff_met -> true.
    marquee_db::seed::seed_defaults(&pools).await.unwrap();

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
async fn rollups_simple_mode_rejects_junk_preserves_seadex_and_isolates_specials() {
    use marquee_db::entities::{
        episodes, media_file_episodes, media_files, quality_profiles, seasons,
        version_target_episodes,
    };
    use marquee_db::rollups::{
        load_domain_quality_profile_in_tx, recompute_target_rollups,
        recompute_target_rollups_with_options,
    };
    use marquee_domain::quality::{QualityProfile, QualityTierConfig, SimpleProfileConfig};
    use marquee_domain::{QualityProfileId, VersionTargetId};
    use sea_orm::{ColumnTrait, QueryFilter};

    let (_dir, pools) = open_sqlite_temp().await;
    let now = Utc::now().fixed_offset();

    // 1. Simple mode with ruleset = None must reject junk/3D/bad-group files for cutoff_met
    //    and preserve SeaDex +3000 score on offline rescore when prefer_seadex = true.
    let watch_asap = quality_profiles::Entity::find()
        .filter(quality_profiles::Column::Name.eq("Watch ASAP (Movies)"))
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();

    let (junk_vt_id, seadex_vt_id, seadex_file_id, series_vt_id) = pools
        .write_tx(|tx| {
            let prof_id = watch_asap.id;
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("Rollup Hardening".to_string()),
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
                    path: Set("/media/rollup-hardening".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Movie 1: 3D junk release by known bad group YTS -> must NOT meet Simple cutoff
                let m1 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Junk Movie".to_string()),
                    sort_title: Set("junk movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt1 = version_targets::ActiveModel {
                    media_item_id: Set(m1.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Junk Movie (2025)".to_string()),
                    quality_profile_id: Set(Some(prof_id)),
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
                media_files::ActiveModel {
                    version_target_id: Set(vt1.id),
                    relative_path: Set("Junk.Movie.2025.1080p.WEBDL.3D-YTS.mkv".to_string()),
                    size_bytes: Set(2_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(50)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Movie 2: Anime archival SeaDex-scored file
                let m2 = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Anime Movie".to_string()),
                    sort_title: Set("anime movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt2 = version_targets::ActiveModel {
                    media_item_id: Set(m2.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Anime Movie (2025)".to_string()),
                    quality_profile_id: Set(Some(prof_id)),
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
                let f2 = media_files::ActiveModel {
                    version_target_id: Set(vt2.id),
                    relative_path: Set("Anime.Movie.2025.1080p.BluRay.10bit.FLAC-SCY.mkv".to_string()),
                    size_bytes: Set(5_000_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("Bluray-1080p".to_string())),
                    custom_format_score: Set(Some(3250)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Series with 1 monitored aired S01E01 (has cutoff file), 1 unmonitored S01E02 (has file),
                // and 1 unmonitored Season 0 special (has low-quality file)
                let tv_lib = libraries::ActiveModel {
                    name: Set("TV Rollup".to_string()),
                    media_type: Set("series".to_string()),
                    scan_quality_profile_mode: Set("none".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let tv_rf = root_folders::ActiveModel {
                    library_id: Set(tv_lib.id),
                    path: Set("/media/tv-rollup".to_string()),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let show = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Specials Show".to_string()),
                    sort_title: Set("specials show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s0 = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(0),
                    name: Set(Some("Specials".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(show.id),
                    season_number: Set(1),
                    name: Set(Some("Season 1".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep_sp = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s0.id),
                    season_number: Set(0),
                    episode_number: Set(1),
                    air_date: Set(Some("2024-01-01".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep1 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    air_date: Set(Some("2024-01-02".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep2 = episodes::ActiveModel {
                    media_item_id: Set(show.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(2),
                    air_date: Set(Some("2024-01-09".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt_tv = version_targets::ActiveModel {
                    media_item_id: Set(show.id),
                    library_id: Set(tv_lib.id),
                    root_folder_id: Set(tv_rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Specials Show".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for (eid, mon) in [(ep_sp.id, false), (ep1.id, true), (ep2.id, false)] {
                    version_target_episodes::ActiveModel {
                        version_target_id: Set(vt_tv.id),
                        episode_id: Set(eid),
                        monitored: Set(mon),
                        has_file: Set(false),
                        cutoff_met: Set(false),
                    }
                    .insert(tx)
                    .await?;
                }
                // Attach good 1080p file to ep1 & ep2, and 480p SD file to unmonitored special ep_sp.
                let f_ep1 = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Season 01/Show.S01E01.1080p.WEBDL.mkv".to_string()),
                    size_bytes: Set(1_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(100)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f_ep2 = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Season 01/Show.S01E02.1080p.WEBDL.mkv".to_string()),
                    size_bytes: Set(1_000_000),
                    resolution: Set(Some("1080p".to_string())),
                    quality_tier: Set(Some("WEBDL-1080p".to_string())),
                    custom_format_score: Set(Some(100)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let f_sp = media_files::ActiveModel {
                    version_target_id: Set(vt_tv.id),
                    relative_path: Set("Specials/Show.S00E01.SD.mkv".to_string()),
                    size_bytes: Set(500_000),
                    resolution: Set(Some("480p".to_string())),
                    quality_tier: Set(Some("SD".to_string())),
                    custom_format_score: Set(Some(0)),
                    discovered_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                for (fid, eid) in [(f_ep1.id, ep1.id), (f_ep2.id, ep2.id), (f_sp.id, ep_sp.id)] {
                    media_file_episodes::ActiveModel {
                        media_file_id: Set(fid),
                        episode_id: Set(eid),
                    }
                    .insert(tx)
                    .await?;
                }

                Ok::<_, sea_orm::DbErr>((vt1.id, vt2.id, f2.id, vt_tv.id))
            })
        })
        .await
        .unwrap();

    // Check 1: Simple mode rejects 3D/YTS file even with ruleset = None.
    let junk_snap = pools
        .write_tx(|tx| {
            let prof_id = QualityProfileId::new(watch_asap.id);
            Box::pin(async move {
                let prof = load_domain_quality_profile_in_tx(tx, prof_id)
                    .await?
                    .unwrap();
                recompute_target_rollups(tx, VersionTargetId::new(junk_vt_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !junk_snap.cutoff_met,
        "Simple mode must reject 3D/YTS junk file for cutoff_met"
    );

    // Check 2: Offline rescore with prefer_seadex preserves SeaDex +3000 score.
    let seadex_prof = QualityProfile {
        id: QualityProfileId::new(999),
        name: "Anime Archival".to_string(),
        media_type: "anime".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "Bluray-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![QualityTierConfig {
            name: "Bluray-1080p".to_string(),
            allowed: true,
            min_mb_per_min: None,
            max_mb_per_min: None,
            group: None,
        }],
        format_scores: Default::default(),
        source: "simple".to_string(),
        external_id: None,
        simple_config: SimpleProfileConfig::for_anime_preset("archival_bd"),
    };
    let seadex_snap = pools
        .write_tx(|tx| {
            let prof = seadex_prof.clone();
            Box::pin(async move {
                recompute_target_rollups_with_options(
                    tx,
                    VersionTargetId::new(seadex_vt_id),
                    Some(&prof),
                    None,
                    true,
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert!(seadex_snap.cutoff_met);
    let seadex_file_after = media_files::Entity::find_by_id(seadex_file_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        seadex_file_after.custom_format_score,
        Some(3250),
        "offline rescore must preserve SeaDex bonus when prefer_seadex is enabled"
    );

    // Check 3: Series rollup keeps available_episode_count <= monitored_episode_count
    // and ignores unmonitored Season 0 special.
    let tv_prof = QualityProfile {
        id: QualityProfileId::new(998),
        name: "TV 1080p".to_string(),
        media_type: "series".to_string(),
        upgrade_allowed: true,
        cutoff_quality: "WEBDL-1080p".to_string(),
        min_format_score: 0,
        cutoff_format_score: 0,
        min_upgrade_increment: 1,
        qualities: vec![
            QualityTierConfig {
                name: "WEBDL-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            },
            QualityTierConfig {
                name: "SD".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                group: None,
            },
        ],
        format_scores: Default::default(),
        source: "custom".to_string(),
        external_id: None,
        simple_config: None,
    };
    let tv_snap = pools
        .write_tx(|tx| {
            let prof = tv_prof.clone();
            Box::pin(async move {
                recompute_target_rollups(tx, VersionTargetId::new(series_vt_id), Some(&prof), None)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tv_snap.monitored_episode_count, 1);
    assert_eq!(
        tv_snap.available_episode_count, 1,
        "available_episode_count must not exceed monitored_episode_count due to unmonitored eps/specials"
    );
    assert_eq!(tv_snap.missing_monitored_count, 0);
    assert!(tv_snap.cutoff_met);
}

async fn assert_rejected_sql(pools: &DbPools, sql: &str, label: &str) {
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

async fn assert_wave4_check_constraints_parity(pools: &DbPools) {
    use marquee_db::entities::quality_profiles;

    let now = Utc::now().to_rfc3339();
    let now_fixed = Utc::now().fixed_offset();

    // Seed temporary parent rows needed for FK-constrained tables (media_files, pending_delayed_grabs, quality_profile_items).
    let (lib_id, item_id, vt_id, qp_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let qp = quality_profiles::ActiveModel {
                    name: Set("Wave4 Check Parity QP".to_string()),
                    media_type: Set("movie".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("WEBDL-1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("custom".to_string()),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let lib = libraries::ActiveModel {
                    name: Set("Wave4 Check Parity Lib".to_string()),
                    media_type: Set("movie".to_string()),
                    scan_quality_profile_mode: Set("none".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set("/tmp/wave4-check-parity".to_string()),
                    is_default: Set(true),
                    created_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set("Wave4 Check Movie".to_string()),
                    sort_title: Set("wave4 check movie".to_string()),
                    status: Set("released".to_string()),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set("Wave4 Check Movie".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    created_at: Set(now_fixed),
                    updated_at: Set(now_fixed),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((lib.id, item.id, vt.id, qp.id))
            })
        })
        .await
        .expect("insert wave4 parity parent rows");

    // 1 & 2. libraries: default_minimum_availability & default_monitor_preset
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO libraries (name, media_type, default_minimum_availability, created_at, updated_at) \
             VALUES ('Bad MinAvail Lib', 'movie', 'soonish', '{now}', '{now}')"
        ),
        "invalid libraries.default_minimum_availability",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO libraries (name, media_type, default_monitor_preset, created_at, updated_at) \
             VALUES ('Bad Preset Lib', 'movie', 'bogus_preset', '{now}', '{now}')"
        ),
        "invalid libraries.default_monitor_preset",
    )
    .await;

    // 3. download_blocklist: protocol
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO download_blocklist (protocol, release_title, reason, created_at) \
             VALUES ('ftp', 'Bad.Release.mkv', 'test', '{now}')"
        ),
        "invalid download_blocklist.protocol",
    )
    .await;

    // 4. activity_history: protocol
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO activity_history (event_type, source_title, protocol, created_at) \
             VALUES ('grabbed', 'Bad.Release.mkv', 'ftp', '{now}')"
        ),
        "invalid activity_history.protocol",
    )
    .await;

    // 5. profile_sync_sources: media_type
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO profile_sync_sources (name, kind, repo_url, branch, media_type, created_at, updated_at) \
             VALUES ('Bad Source', 'trash', 'https://example.com', 'main', 'podcast', '{now}', '{now}')"
        ),
        "invalid profile_sync_sources.media_type",
    )
    .await;

    // 6. media_files: size_bytes >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_files (version_target_id, relative_path, size_bytes, discovered_at) \
             VALUES ({vt_id}, 'bad-size.mkv', -100, '{now}')"
        ),
        "negative media_files.size_bytes",
    )
    .await;

    // 7. pending_delayed_grabs: size_bytes IS NULL OR size_bytes >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO pending_delayed_grabs (media_item_id, version_target_id, protocol, release_title, download_url_enc, size_bytes, reason, published_at, grab_after_at, state, created_at, updated_at) \
             VALUES ({item_id}, {vt_id}, 'torrent', 'Bad.Delay.mkv', 'enc', -1, 'delay', '{now}', '{now}', 'pending', '{now}', '{now}')"
        ),
        "negative pending_delayed_grabs.size_bytes",
    )
    .await;

    // 8. jobs: attempts, progress_current, progress_total >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO jobs (kind, queue_class, state, attempts, max_attempts, run_after, created_at) \
             VALUES ('library_scan', 'fast', 'queued', -1, 1, '{now}', '{now}')"
        ),
        "negative jobs.attempts",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO jobs (kind, queue_class, state, progress_current, max_attempts, run_after, created_at) \
             VALUES ('library_scan', 'fast', 'queued', -5, 1, '{now}', '{now}')"
        ),
        "negative jobs.progress_current",
    )
    .await;

    // 9. outbox_events: attempts >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO outbox_events (topic, payload_json, state, attempts, next_attempt_at, created_at) \
             VALUES ('test.topic', '{{}}', 'pending', -1, '{now}', '{now}')"
        ),
        "negative outbox_events.attempts",
    )
    .await;

    // 10. delay_profiles: delay mins >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO delay_profiles (name, preferred_protocol, usenet_delay_mins, created_at, updated_at) \
             VALUES ('Bad Delay', 'usenet', -10, '{now}', '{now}')"
        ),
        "negative delay_profiles.usenet_delay_mins",
    )
    .await;

    // 11. quality_definitions: min_mb_per_min >= 0, max >= min, preferred >= 0
    assert_rejected_sql(
        pools,
        "INSERT INTO quality_definitions (quality_name, title, min_mb_per_min, max_mb_per_min) \
         VALUES ('Bad-QD-Range', 'Bad', 50.0, 10.0)",
        "quality_definitions.max_mb_per_min < min_mb_per_min",
    )
    .await;
    assert_rejected_sql(
        pools,
        "INSERT INTO quality_definitions (quality_name, title, min_mb_per_min, preferred_mb_per_min) \
         VALUES ('Bad-QD-Pref', 'Bad', 1.0, -5.0)",
        "negative quality_definitions.preferred_mb_per_min",
    )
    .await;

    // 12. quality_profile_items: min >= 0 and max >= min
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO quality_profile_items (quality_profile_id, position, quality_name, min_mb_per_min, max_mb_per_min) \
             VALUES ({qp_id}, 1, 'WEBDL-1080p', 40.0, 20.0)"
        ),
        "quality_profile_items.max_mb_per_min < min_mb_per_min",
    )
    .await;

    // 13. indexers: rate_limit_per_min > 0 and counters >= 0
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO indexers (name, protocol, base_url, rate_limit_per_min, created_at, updated_at) \
             VALUES ('Bad Indexer Zero Rate', 'torznab', 'https://idx.example', 0, '{now}', '{now}')"
        ),
        "indexers.rate_limit_per_min = 0",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO indexers (name, protocol, base_url, minimum_seeders, created_at, updated_at) \
             VALUES ('Bad Indexer Neg Seeders', 'torznab', 'https://idx.example', -1, '{now}', '{now}')"
        ),
        "negative indexers.minimum_seeders",
    )
    .await;

    // Cleanup temporary parent rows so PostgreSQL test runs remain idempotent.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                version_targets::Entity::delete_by_id(vt_id).exec(tx).await?;
                media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                libraries::Entity::delete_by_id(lib_id).exec(tx).await?;
                quality_profiles::Entity::delete_by_id(qp_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("cleanup wave4 parity parent rows");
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

async fn assert_requests_and_watchlist_constraints_parity(pools: &DbPools) {
    use marquee_db::entities::{
        media_request_seasons, media_requests, quality_profiles, role_request_profile_grants,
        role_request_quotas, user_identities, user_request_profile_grants, user_request_quotas,
        user_watchlist_items, users,
    };
    use sea_orm::{ColumnTrait, QueryFilter};

    let backend = pools.read().conn().get_database_backend();
    let now = Utc::now().fixed_offset();
    let now_str = Utc::now().to_rfc3339();
    let test_uid = uuid::Uuid::new_v4().to_string();

    // Seed a temporary user + quality profile + role lookup for FK-backed constraint checks.
    let (profile_id, role_id) = pools
        .write_tx(|tx| {
            let uid = test_uid.clone();
            Box::pin(async move {
                users::ActiveModel {
                    id: Set(uid),
                    username: Set(format!("req_parity_{}", uuid::Uuid::new_v4().simple())),
                    email: Set(None),
                    password_hash: Set(Some("hash".to_string())),
                    disabled: Set(false),
                    preferences_json: Set("{}".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                let qp = quality_profiles::ActiveModel {
                    name: Set(format!("Req Parity QP {}", uuid::Uuid::new_v4().simple())),
                    media_type: Set("movie".to_string()),
                    mode: Set("advanced".to_string()),
                    upgrade_allowed: Set(true),
                    cutoff_quality: Set("bluray_1080p".to_string()),
                    min_format_score: Set(0),
                    cutoff_format_score: Set(0),
                    min_upgrade_increment: Set(1),
                    source: Set("user".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let role = roles::Entity::find()
                    .filter(roles::Column::Name.eq("Requester"))
                    .one(tx)
                    .await?
                    .expect("Requester built-in role seeded");
                Ok::<_, sea_orm::DbErr>((qp.id, role.id))
            })
        })
        .await
        .expect("insert parity fixtures");

    // 1. media_requests CHECK constraints (invalid status, invalid source, invalid media_type, tmdb_id <= 0).
    for (label, sql) in [
        (
            "invalid media_requests.status",
            format!(
                "INSERT INTO media_requests (user_id, media_type, tmdb_id, title, quality_profile_id, status, source, monitor_future_seasons, created_at, updated_at) \
                 VALUES ('{test_uid}', 'movie', 603, 'Matrix', {profile_id}, 'bogus', 'manual', false, '{now_str}', '{now_str}')"
            ),
        ),
        (
            "invalid media_requests.source",
            format!(
                "INSERT INTO media_requests (user_id, media_type, tmdb_id, title, quality_profile_id, status, source, monitor_future_seasons, created_at, updated_at) \
                 VALUES ('{test_uid}', 'movie', 603, 'Matrix', {profile_id}, 'pending', 'invalid_src', false, '{now_str}', '{now_str}')"
            ),
        ),
        (
            "non-positive media_requests.tmdb_id",
            format!(
                "INSERT INTO media_requests (user_id, media_type, tmdb_id, title, quality_profile_id, status, source, monitor_future_seasons, created_at, updated_at) \
                 VALUES ('{test_uid}', 'movie', 0, 'Matrix', {profile_id}, 'pending', 'manual', false, '{now_str}', '{now_str}')"
            ),
        ),
        (
            "invalid user_request_profile_grants.effect",
            format!(
                "INSERT INTO user_request_profile_grants (user_id, media_type, quality_profile_id, effect, created_at, updated_at) \
                 VALUES ('{test_uid}', 'movie', {profile_id}, 'allow', '{now_str}', '{now_str}')"
            ),
        ),
        (
            "invalid user_watchlist_items.source",
            format!(
                "INSERT INTO user_watchlist_items (user_id, media_type, tmdb_id, title, source, added_at) \
                 VALUES ('{test_uid}', 'movie', 603, 'Matrix', 'trakt', '{now_str}')"
            ),
        ),
        (
            "negative role_request_quotas.movie_limit",
            format!(
                "INSERT INTO role_request_quotas (role_id, movie_limit, updated_at) \
                 VALUES ({role_id}, -1, '{now_str}')"
            ),
        ),
        (
            "zero user_request_quotas.tv_window_days",
            format!(
                "INSERT INTO user_request_quotas (user_id, tv_window_days, updated_at) \
                 VALUES ('{test_uid}', 0, '{now_str}')"
            ),
        ),
    ] {
        let res = pools
            .write_tx(|tx| {
                let s = sql.clone();
                Box::pin(async move { tx.execute_raw(Statement::from_string(backend, s)).await })
            })
            .await;
        assert!(
            res.is_err(),
            "CHECK constraint must reject {label} on {:?}",
            pools.engine()
        );
    }

    // 2. Valid inserts + unique constraints + ON DELETE CASCADE + user_identities.access_token_enc.
    let req_id = pools
        .write_tx(|tx| {
            let uid = test_uid.clone();
            Box::pin(async move {
                let req = media_requests::ActiveModel {
                    user_id: Set(uid.clone()),
                    media_type: Set("series".to_string()),
                    tmdb_id: Set(1396),
                    title: Set("Breaking Bad".to_string()),
                    quality_profile_id: Set(profile_id),
                    status: Set("pending".to_string()),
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
                    status: Set("pending".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                role_request_profile_grants::ActiveModel {
                    role_id: Set(role_id),
                    media_type: Set("movie".to_string()),
                    quality_profile_id: Set(profile_id),
                    auto_approve: Set(Some(false)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_request_profile_grants::ActiveModel {
                    user_id: Set(uid.clone()),
                    media_type: Set("movie".to_string()),
                    quality_profile_id: Set(profile_id),
                    effect: Set("grant".to_string()),
                    auto_approve: Set(Some(true)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                role_request_quotas::ActiveModel {
                    role_id: Set(role_id),
                    movie_limit: Set(Some(5)),
                    movie_window_days: Set(Some(7)),
                    tv_limit: Set(Some(2)),
                    tv_window_days: Set(Some(7)),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                user_request_quotas::ActiveModel {
                    user_id: Set(uid.clone()),
                    movie_limit: Set(Some(0)),
                    movie_window_days: Set(None),
                    tv_limit: Set(None),
                    tv_window_days: Set(None),
                    updated_at: Set(now),
                }
                .insert(tx)
                .await?;
                user_watchlist_items::ActiveModel {
                    user_id: Set(uid.clone()),
                    media_type: Set("movie".to_string()),
                    tmdb_id: Set(603),
                    title: Set("The Matrix".to_string()),
                    source: Set("local".to_string()),
                    added_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_identities::ActiveModel {
                    user_id: Set(uid),
                    provider: Set("plex".to_string()),
                    provider_subject: Set(format!("plex-sub-{}", uuid::Uuid::new_v4().simple())),
                    metadata_json: Set(None),
                    access_token_enc: Set(Some("enc:v1:test".to_string())),
                    token_updated_at: Set(Some(now)),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(req.id)
            })
        })
        .await
        .expect("insert valid requests & watchlist rows");

    // Duplicate (request_id, season_number) must fail unique index.
    let dup_season = pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_request_seasons::ActiveModel {
                    request_id: Set(req_id),
                    season_number: Set(1),
                    status: Set("pending".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await;
    assert!(
        dup_season.is_err(),
        "unique index must reject duplicate (request_id, season_number)"
    );

    // Negative season_number must fail CHECK constraint.
    let neg_season = pools
        .write_tx(|tx| {
            let s = format!(
                "INSERT INTO media_request_seasons (request_id, season_number, status, created_at, updated_at) VALUES ({req_id}, -1, 'pending', '{now_str}', '{now_str}')"
            );
            Box::pin(async move { tx.execute_raw(Statement::from_string(backend, s)).await })
        })
        .await;
    assert!(
        neg_season.is_err(),
        "CHECK constraint must reject negative season_number"
    );

    // Clean up parity fixtures (deleting user cascades requests, seasons, overrides, quotas, watchlist, identities).
    pools
        .write_tx(|tx| {
            let uid = test_uid.clone();
            Box::pin(async move {
                role_request_profile_grants::Entity::delete_many()
                    .filter(role_request_profile_grants::Column::QualityProfileId.eq(profile_id))
                    .exec(tx)
                    .await?;
                role_request_quotas::Entity::delete_by_id(role_id).exec(tx).await?;
                users::Entity::delete_by_id(uid).exec(tx).await?;
                quality_profiles::Entity::delete_by_id(profile_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("cleanup requests parity fixtures");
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

    // 1. Connect, apply all migrations + seed defaults, then close to open single writer for Migrator::down(1).
    let pools = DbPools::connect_and_migrate(&url)
        .await
        .expect("connect and migrate");
    marquee_db::seed::seed_defaults(&pools)
        .await
        .expect("seed defaults");
    let role_id = roles::Entity::find()
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("seeded role")
        .id;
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

    // 2. Roll back migrations 0020 and 0019 so legacy pre-0019 schema is active.
    Migrator::down(&conn, Some(2))
        .await
        .expect("m0020+m0019::down must succeed cleanly");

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

    Migrator::down(&conn, Some(1))
        .await
        .expect("m0020::down must succeed cleanly");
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
        .expect("m0020::up re-apply must succeed cleanly");
}


