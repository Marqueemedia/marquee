use std::collections::HashMap;
use std::future::Future;

use sea_orm_migration::sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, Value};

/// Execute a SQLite table rebuild sequence safely:
/// 1. Snapshots `sqlite_sequence` high-water marks for every table in `rebuilt_tables`.
/// 2. Disables `PRAGMA foreign_keys` outside the transaction, then runs `body` inside
///    `BEGIN IMMEDIATE ... COMMIT` (rolling back on error).
/// 3. Restores `sqlite_sequence` high-water marks so deleted IDs are never reused.
/// 4. Unconditionally re-enables `PRAGMA foreign_keys = ON`.
/// 5. Verifies `PRAGMA foreign_key_check` returns zero violations.
///
/// Precondition: `db` must execute all statements on the same SQLite connection (for example,
/// `DbPools`'s `max_connections(1)` SQLite writer pool), because `PRAGMA foreign_keys = OFF` and
/// `BEGIN IMMEDIATE` are connection-scoped session commands.
pub(crate) async fn run_sqlite_table_rebuild<C, F, Fut>(
    db: &C,
    rebuilt_tables: &[&str],
    body: F,
) -> Result<(), DbErr>
where
    C: ConnectionTrait,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<(), DbErr>>,
{
    db.execute_unprepared("PRAGMA foreign_keys = OFF;").await?;

    let rebuild_res: Result<(), DbErr> = async {
        db.execute_unprepared("BEGIN IMMEDIATE;").await?;
        let step_res: Result<(), DbErr> = async {
            let seq_table_exists = db
                .query_one_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
                ))
                .await?
                .is_some();

            let mut saved_seqs: HashMap<&str, i64> = HashMap::new();
            if seq_table_exists {
                for &tbl in rebuilt_tables {
                    let row = db
                        .query_one_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            "SELECT seq FROM sqlite_sequence WHERE name = ?",
                            vec![Value::from(tbl)],
                        ))
                        .await?;
                    if let Some(r) = row
                        && let Ok(seq) = r.try_get_by_index::<i64>(0)
                    {
                        saved_seqs.insert(tbl, seq);
                    }
                }
            }

            body().await?;

            // Preserve prior `sqlite_sequence` high-water marks so deleted autoincrement IDs
            // are never recycled after `DROP TABLE` + `ALTER TABLE ... RENAME TO`.
            if !saved_seqs.is_empty() {
                let seq_exists_now = db
                    .query_one_raw(Statement::from_string(
                        DbBackend::Sqlite,
                        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence'",
                    ))
                    .await?
                    .is_some();
                if seq_exists_now {
                    for (&tbl, &old_seq) in &saved_seqs {
                        let cur_row = db
                            .query_one_raw(Statement::from_sql_and_values(
                                DbBackend::Sqlite,
                                "SELECT seq FROM sqlite_sequence WHERE name = ?",
                                vec![Value::from(tbl)],
                            ))
                            .await?;
                        match cur_row {
                            Some(r) => {
                                let cur_seq = r.try_get_by_index::<i64>(0).unwrap_or(0);
                                if old_seq > cur_seq {
                                    db.execute_raw(Statement::from_sql_and_values(
                                        DbBackend::Sqlite,
                                        "UPDATE sqlite_sequence SET seq = ? WHERE name = ?",
                                        vec![Value::from(old_seq), Value::from(tbl)],
                                    ))
                                    .await?;
                                }
                            }
                            None => {
                                db.execute_raw(Statement::from_sql_and_values(
                                    DbBackend::Sqlite,
                                    "INSERT INTO sqlite_sequence (name, seq) VALUES (?, ?)",
                                    vec![Value::from(tbl), Value::from(old_seq)],
                                ))
                                .await?;
                            }
                        }
                    }
                }
            }

            // Verify FK integrity BEFORE COMMIT (SQLite 12-step ALTER TABLE procedure) so any
            // dangling reference rolls back atomically instead of durably committing corrupt state.
            let fk_violations = db
                .query_all_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "PRAGMA foreign_key_check;",
                ))
                .await?;
            if !fk_violations.is_empty() {
                let first_table = fk_violations[0]
                    .try_get_by_index::<String>(0)
                    .unwrap_or_else(|_| "<unknown>".to_string());
                return Err(DbErr::Migration(format!(
                    "SQLite PRAGMA foreign_key_check reported {} violation(s) after table rebuild (first table: {first_table})",
                    fk_violations.len()
                )));
            }

            Ok(())
        }
        .await;

        match step_res {
            Ok(()) => {
                if let Err(commit_err) = db.execute_unprepared("COMMIT;").await {
                    // Always terminate an open transaction on COMMIT failure so the subsequent
                    // `PRAGMA foreign_keys = ON` is not silently ignored by SQLite.
                    let _ = db.execute_unprepared("ROLLBACK;").await;
                    return Err(commit_err);
                }
                Ok(())
            }
            Err(err) => {
                let _ = db.execute_unprepared("ROLLBACK;").await;
                Err(err)
            }
        }
    }
    .await;

    let fk_on_res = db.execute_unprepared("PRAGMA foreign_keys = ON;").await;
    let fk_enabled = if fk_on_res.is_ok() {
        db.query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA foreign_keys;",
        ))
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get_by_index::<i64>(0).ok())
        == Some(1)
    } else {
        false
    };
    rebuild_res?;
    fk_on_res?;
    if !fk_enabled {
        return Err(DbErr::Migration(
            "SQLite PRAGMA foreign_keys failed to re-enable after table rebuild".to_string(),
        ));
    }

    Ok(())
}
