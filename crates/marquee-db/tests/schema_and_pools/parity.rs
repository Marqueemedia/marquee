//! Dual-DB (SQLite + PostgreSQL) schema introspection, constraint, and concurrency parity tests.
//!
//! Verifies all 89 tables, CHECK constraints, unique indexes, and foreign-key policies match
//! between SQLite and PostgreSQL (enforced strictly when `REQUIRE_POSTGRES_PARITY=true`).

use std::collections::{BTreeMap, BTreeSet};

use chrono::Utc;
use marquee_db::entities::{
    jobs, libraries, library_routing_rules, media_items, roles, root_folders, tags, version_targets,
};
use marquee_db::pools::DbPools;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, Set,
    Statement,
};

use crate::common::{EXPECTED_TABLES, assert_rejected_sql, open_sqlite_temp};

async fn assert_schema_and_constraints(pools: &DbPools) {
    assert_eq!(EXPECTED_TABLES.len(), 110);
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

    // 2. CHECK constraint rejects invalid enum values.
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
    assert_media_artwork_constraints_parity(pools).await;
    assert_m0032_pipeline_and_metadata_parity(pools).await;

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

    // Prevent new unbounded-content columns from using bounded VARCHAR(N) on PostgreSQL
    // (which raises SQLSTATE 22001 while SQLite silently ignores length limits).
    assert_postgres_varchar_bounds_guard(&pools).await;
}

/// Legacy bounded `character varying(N)` columns whose names suggest potentially unbounded
/// content (paths, URLs, filenames, etc.). New columns with these names must use `TEXT`.
/// When an existing column is widened to `TEXT` via migration, remove it from this ratchet.
const LEGACY_BOUNDED_VARCHAR_RATCHET: &[(&str, &str, i32)] = &[
    ("download_clients", "base_url", 512),
    ("download_clients", "seed_relocate_path", 512),
    ("indexers", "api_path", 128),
    ("media_files", "original_filename", 512),
    ("media_files", "relative_path", 512),
    ("media_servers", "base_url", 512),
    ("profile_sync_sources", "repo_url", 512),
    ("remote_path_mappings", "local_path", 512),
    ("remote_path_mappings", "remote_path", 512),
    ("root_folders", "path", 512),
    ("version_targets", "folder_path", 512),
];

fn is_unbounded_content_column(col_name: &str) -> bool {
    let lower = col_name.to_ascii_lowercase();
    if lower.ends_with("_hash") || lower.ends_with("_prefix") {
        return false;
    }
    const RISKY_SUBSTRINGS: &[&str] = &[
        "path", "url", "uri", "dir", "folder", "filename", "error", "msg", "message", "reason",
        "detail", "json", "payload", "guid", "note", "desc", "template", "overview", "bio",
        "secret", "token",
    ];
    RISKY_SUBSTRINGS.iter().any(|sub| lower.contains(sub))
}

async fn assert_postgres_varchar_bounds_guard(pools: &DbPools) {
    let backend = pools.read().conn().get_database_backend();
    let rows = pools
        .read()
        .conn()
        .query_all_raw(Statement::from_string(
            backend,
            "SELECT table_name, column_name, character_maximum_length \
             FROM information_schema.columns \
             WHERE table_schema = current_schema() \
               AND data_type = 'character varying' \
               AND character_maximum_length IS NOT NULL \
             ORDER BY table_name, column_name",
        ))
        .await
        .expect("query PostgreSQL varchar column bounds");

    let ratchet: BTreeMap<(&str, &str), i32> = LEGACY_BOUNDED_VARCHAR_RATCHET
        .iter()
        .map(|&(t, c, max_len)| ((t, c), max_len))
        .collect();
    let mut live_risky: BTreeMap<(String, String), i32> = BTreeMap::new();
    let mut violations = Vec::new();

    for row in rows {
        let table: String = row.try_get_by_index(0).expect("table_name");
        let column: String = row.try_get_by_index(1).expect("column_name");
        let max_len: i32 = row.try_get_by_index(2).expect("character_maximum_length");
        if max_len < 16 {
            violations.push(format!(
                "{table}.{column}: character varying({max_len}) is narrower than minimum 16"
            ));
        }
        if is_unbounded_content_column(&column) {
            live_risky.insert((table, column), max_len);
        }
    }

    for (&(table, column), &expected_len) in &ratchet {
        match live_risky.get(&(table.to_string(), column.to_string())) {
            None => violations.push(format!(
                "{table}.{column}: stale LEGACY_BOUNDED_VARCHAR_RATCHET entry (column is now TEXT or dropped — remove from ratchet)"
            )),
            Some(&actual_len) if actual_len < expected_len => violations.push(format!(
                "{table}.{column}: character varying narrowed from {expected_len} to {actual_len}"
            )),
            Some(&actual_len) if actual_len > expected_len => violations.push(format!(
                "{table}.{column}: character varying widened from {expected_len} to {actual_len} — update ratchet or migrate to TEXT"
            )),
            Some(_) => {}
        }
    }

    for ((table, column), max_len) in &live_risky {
        if !ratchet.contains_key(&(table.as_str(), column.as_str())) {
            violations.push(format!(
                "{table}.{column}: bounded character varying({max_len}) on unbounded-content column — use `.text()` instead of `.string_len(...)` to avoid PostgreSQL SQLSTATE 22001 truncation failures"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "PostgreSQL VARCHAR(N) column-length parity guard violations:\n{}",
        violations.join("\n")
    );
}

#[test]
fn unbounded_content_column_classifier_matches_expected_names() {
    for risky in [
        "relative_path",
        "base_url",
        "last_error",
        "payload_json",
        "download_url",
        "original_filename",
    ] {
        assert!(
            is_unbounded_content_column(risky),
            "expected '{risky}' to be classified as unbounded-content"
        );
    }
    for safe in ["token_hash", "key_prefix", "media_type", "status", "name"] {
        assert!(
            !is_unbounded_content_column(safe),
            "expected '{safe}' to not be classified as unbounded-content"
        );
    }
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
    let il = &schema["import_lists"];
    for (from_col, ref_table) in [
        ("target_library_id", "libraries"),
        ("quality_profile_id", "quality_profiles"),
        ("root_folder_id", "root_folders"),
        ("request_user_id", "users"),
    ] {
        assert!(
            il.foreign_keys.contains(&ForeignKeySpec {
                from_columns: vec![from_col.to_string()],
                ref_table: ref_table.to_string(),
                to_columns: vec!["id".to_string()],
                on_delete: "SET NULL".to_string(),
            }),
            "import_lists must preserve FK {from_col} -> {ref_table}(id) ON DELETE SET NULL after m0024 rebuild"
        );
    }
}


pub(crate) async fn assert_wave4_check_constraints_parity(pools: &DbPools) {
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
                let role = roles::ActiveModel {
                    name: Set(format!("ParityRequester_{}", uuid::Uuid::new_v4())),
                    description: Set("Parity fixture role".to_string()),
                    is_system: Set(false),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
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
                 VALUES ('{test_uid}', 'movie', 603, 'Matrix', 'invalid_wl_src', '{now_str}')"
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
        (
            "invalid import_lists.provider",
            format!(
                "INSERT INTO import_lists (name, provider, config_json, created_at, updated_at) \
                 VALUES ('Bad Scraper List', 'imdb_scraper', '{{}}', '{now_str}', '{now_str}')"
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

    // 2b. Verify all 5 expanded import_lists providers (m0024) are accepted identically on SQLite & PostgreSQL.
    let expanded_list_ids: Vec<i64> = pools
        .write_tx(|tx| {
            Box::pin(async move {
                use marquee_db::entities::import_lists;
                let mut ids = Vec::new();
                for provider in [
                    "tmdb",
                    "plex",
                    "letterboxd",
                    "custom_json",
                    "custom_rss",
                    "simkl",
                    "anilist",
                    "myanimelist",
                ] {
                    let row = import_lists::ActiveModel {
                        name: Set(format!("Parity {provider}")),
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
                    ids.push(row.id);
                }
                Ok::<_, sea_orm::DbErr>(ids)
            })
        })
        .await
        .expect("insert all 5 expanded import_lists providers on both DB engines");

    // Clean up parity fixtures (deleting user cascades requests, seasons, overrides, quotas, watchlist, identities).
    pools
        .write_tx(|tx| {
            let uid = test_uid.clone();
            let expanded_list_ids = expanded_list_ids.clone();
            Box::pin(async move {
                use marquee_db::entities::import_lists;
                import_lists::Entity::delete_many()
                    .filter(import_lists::Column::Id.is_in(expanded_list_ids))
                    .exec(tx)
                    .await?;
                role_request_profile_grants::Entity::delete_many()
                    .filter(role_request_profile_grants::Column::QualityProfileId.eq(profile_id))
                    .exec(tx)
                    .await?;
                role_request_quotas::Entity::delete_by_id(role_id).exec(tx).await?;
                roles::Entity::delete_by_id(role_id).exec(tx).await?;
                users::Entity::delete_by_id(uid).exec(tx).await?;
                quality_profiles::Entity::delete_by_id(profile_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("cleanup requests parity fixtures");
}

async fn assert_media_artwork_constraints_parity(pools: &DbPools) {
    use marquee_db::entities::{collections, media_artwork, seasons};
    use sea_orm::{ColumnTrait, QueryFilter};

    let now = Utc::now().fixed_offset();
    let now_str = now.to_rfc3339();

    let (item_id, season_id, col_id) = pools
        .write_tx(|tx| {
            Box::pin(async move {
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Artwork Parity Show".to_string()),
                    sort_title: Set("artwork parity show".to_string()),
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
                    name: Set(Some("Season 1".to_string())),
                    overview: Set(None),
                    poster_url: Set(Some("https://image.tmdb.org/t/p/w500/s1.jpg".to_string())),
                    air_date: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let col = collections::ActiveModel {
                    tmdb_id: Set(987_654_321),
                    title: Set("Artwork Parity Collection".to_string()),
                    overview: Set(None),
                    poster_url: Set(Some("https://image.tmdb.org/t/p/w500/col.jpg".to_string())),
                    backdrop_url: Set(None),
                    monitored: Set(false),
                    library_id: Set(None),
                    root_folder_id: Set(None),
                    quality_profile_id: Set(None),
                    minimum_availability: Set("released".to_string()),
                    search_on_add: Set(false),
                    last_synced_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>((item.id, season.id, col.id))
            })
        })
        .await
        .expect("insert artwork parity owners");

    // 0 owners and 2 owners must be rejected.
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (kind, source_url, source_url_hash, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ('poster', 'https://example.com/a.jpg', 'abc', 0, 0, 'pending', 0, '{now_str}')"
        ),
        "media_artwork with zero owners",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (media_item_id, collection_id, kind, source_url, source_url_hash, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ({item_id}, {col_id}, 'poster', 'https://example.com/a.jpg', 'abc', 0, 0, 'pending', 0, '{now_str}')"
        ),
        "media_artwork with two owners",
    )
    .await;
    // Invalid kind, state, and format must be rejected.
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (media_item_id, kind, source_url, source_url_hash, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ({item_id}, 'thumbnail', 'https://example.com/a.jpg', 'abc', 0, 0, 'pending', 0, '{now_str}')"
        ),
        "media_artwork invalid kind",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (media_item_id, kind, source_url, source_url_hash, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ({item_id}, 'poster', 'https://example.com/a.jpg', 'abc', 0, 0, 'bogus', 0, '{now_str}')"
        ),
        "media_artwork invalid state",
    )
    .await;
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (media_item_id, kind, source_url, source_url_hash, format, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ({item_id}, 'poster', 'https://example.com/a.jpg', 'abc', 'svg', 0, 0, 'pending', 0, '{now_str}')"
        ),
        "media_artwork invalid format",
    )
    .await;

    // Insert one row for each owner type (including 'evicted' state added in m0031) and verify
    // partial unique index blocks duplicate.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_artwork::ActiveModel {
                    media_item_id: Set(Some(item_id)),
                    season_id: Set(None),
                    collection_id: Set(None),
                    kind: Set("fanart".to_string()),
                    source_url: Set("https://example.com/evicted.jpg".to_string()),
                    source_url_hash: Set("ev1".to_string()),
                    byte_size: Set(0),
                    variants_mask: Set(0),
                    state: Set("evicted".to_string()),
                    failure_count: Set(0),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await
                .expect("media_artwork state='evicted' must be accepted after m0031");
                media_artwork::ActiveModel {
                    media_item_id: Set(Some(item_id)),
                    season_id: Set(None),
                    collection_id: Set(None),
                    kind: Set("poster".to_string()),
                    source_url: Set("https://image.tmdb.org/t/p/w500/m.jpg".to_string()),
                    source_url_hash: Set("h1".to_string()),
                    byte_size: Set(0),
                    variants_mask: Set(0),
                    state: Set("pending".to_string()),
                    failure_count: Set(0),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_artwork::ActiveModel {
                    media_item_id: Set(None),
                    season_id: Set(Some(season_id)),
                    collection_id: Set(None),
                    kind: Set("poster".to_string()),
                    source_url: Set("https://image.tmdb.org/t/p/w500/s1.jpg".to_string()),
                    source_url_hash: Set("h2".to_string()),
                    byte_size: Set(0),
                    variants_mask: Set(0),
                    state: Set("pending".to_string()),
                    failure_count: Set(0),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                media_artwork::ActiveModel {
                    media_item_id: Set(None),
                    season_id: Set(None),
                    collection_id: Set(Some(col_id)),
                    kind: Set("poster".to_string()),
                    source_url: Set("https://image.tmdb.org/t/p/w500/col.jpg".to_string()),
                    source_url_hash: Set("h3".to_string()),
                    byte_size: Set(0),
                    variants_mask: Set(0),
                    state: Set("pending".to_string()),
                    failure_count: Set(0),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("insert artwork rows for all 3 owners");

    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO media_artwork (media_item_id, kind, source_url, source_url_hash, byte_size, variants_mask, state, failure_count, updated_at) \
             VALUES ({item_id}, 'poster', 'https://example.com/dup.jpg', 'dup', 0, 0, 'pending', 0, '{now_str}')"
        ),
        "duplicate media_artwork (media_item_id, kind)",
    )
    .await;

    // ON DELETE CASCADE for season, media_item, and collection.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                seasons::Entity::delete_by_id(season_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete season");
    assert_eq!(
        media_artwork::Entity::find()
            .filter(media_artwork::Column::SeasonId.eq(season_id))
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );

    pools
        .write_tx(|tx| {
            Box::pin(async move {
                media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                collections::Entity::delete_by_id(col_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete media_item and collection");
    assert_eq!(
        media_artwork::Entity::find()
            .filter(media_artwork::Column::MediaItemId.eq(item_id))
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        media_artwork::Entity::find()
            .filter(media_artwork::Column::CollectionId.eq(col_id))
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );
}

async fn assert_m0032_pipeline_and_metadata_parity(pools: &DbPools) {
    use marquee_db::entities::{
        activity_history, activity_history_episodes, download_blocklist,
        download_blocklist_episodes, download_clients, episodes, libraries, media_items,
        pending_delayed_grabs, root_folders, seasons, tracked_downloads, version_targets,
    };
    let now = Utc::now().fixed_offset();
    let suffix = uuid::Uuid::new_v4().simple().to_string();

    let (lib_id, item_id, dc_id, pdg_id, hist_id, bl_id, td_seeding_id, td_active_id) = pools
        .write_tx(|tx| {
            let suffix = suffix.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set(format!("m0032-parity-{suffix}")),
                    media_type: Set("series".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(format!("/m0032-parity-{suffix}")),
                    is_default: Set(true),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set(format!("M0032 Parity {suffix}")),
                    original_title: Set(Some("Original M0032".to_string())),
                    sort_title: Set(format!("m0032 parity {suffix}")),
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
                    tvdb_id: Set(Some(99887766)),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let vt = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("Default".to_string()),
                    folder_path: Set(format!("m0032-parity-{suffix}")),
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
                let dc = download_clients::ActiveModel {
                    name: Set(format!("m0032-dc-{suffix}")),
                    client_type: Set("qbittorrent".to_string()),
                    protocol: Set("torrent".to_string()),
                    base_url: Set("http://localhost:8080".to_string()),
                    priority: Set(1),
                    enabled: Set(true),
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
                    release_title: Set(format!("m0032-pdg-{suffix}")),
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
                // imported_seeding + active sibling sharing (client_id, external_id) must succeed.
                let ext = format!("ext-m0032-{suffix}");
                let td_seeding = tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some(ext.clone())),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("m0032-seeding".to_string()),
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
                let td_active = tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc.id)),
                    external_id: Set(Some(ext)),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("m0032-active".to_string()),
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
                    source_title: Set(format!("m0032-hist-{suffix}")),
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
                    release_title: Set(format!("m0032-bl-{suffix}")),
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
                Ok::<_, sea_orm::DbErr>((
                    lib.id,
                    item.id,
                    dc.id,
                    pdg.id,
                    hist.id,
                    bl.id,
                    td_seeding.id,
                    td_active.id,
                ))
            })
        })
        .await
        .expect("insert m0032 parity fixtures");

    // Duplicate active row with same (client_id, external_id) must be rejected.
    let now_str = now.to_rfc3339();
    assert_rejected_sql(
        pools,
        &format!(
            "INSERT INTO tracked_downloads (client_id, external_id, protocol, release_title, state, retry_count, fallback_triggered, files_checked, grabbed_at, updated_at) \
             VALUES ({dc_id}, 'ext-m0032-{suffix}', 'torrent', 'dup', 'downloading', 0, false, false, '{now_str}', '{now_str}')"
        ),
        "duplicate active tracked_downloads (client_id, external_id)",
    )
    .await;

    // Deleting download_client sets pending_delayed_grabs.download_client_id = NULL.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                download_clients::Entity::delete_by_id(dc_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete download client");
    let pdg_after = pending_delayed_grabs::Entity::find_by_id(pdg_id)
        .one(pools.read().conn())
        .await
        .unwrap()
        .expect("pending_delayed_grabs row must survive client delete");
    assert_eq!(pdg_after.download_client_id, None);

    // Deleting history/blocklist cascades to episode join tables; clean up fixtures.
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                activity_history::Entity::delete_by_id(hist_id).exec(tx).await?;
                download_blocklist::Entity::delete_by_id(bl_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("delete history and blocklist");
    assert_eq!(
        activity_history_episodes::Entity::find()
            .filter(activity_history_episodes::Column::ActivityHistoryId.eq(hist_id))
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        download_blocklist_episodes::Entity::find()
            .filter(download_blocklist_episodes::Column::BlocklistId.eq(bl_id))
            .count(pools.read().conn())
            .await
            .unwrap(),
        0
    );
    pools
        .write_tx(|tx| {
            Box::pin(async move {
                tracked_downloads::Entity::delete_many()
                    .filter(tracked_downloads::Column::Id.is_in([td_seeding_id, td_active_id]))
                    .exec(tx)
                    .await?;
                media_items::Entity::delete_by_id(item_id).exec(tx).await?;
                libraries::Entity::delete_by_id(lib_id).exec(tx).await?;
                Ok::<_, sea_orm::DbErr>(())
            })
        })
        .await
        .expect("cleanup m0032 parity fixtures");
}

