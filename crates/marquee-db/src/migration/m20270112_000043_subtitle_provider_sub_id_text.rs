//! Migration 0043: Widen `provider_sub_id` from `VARCHAR(128)` to `TEXT` on subtitle tables.
//!
//! `Jimaku` embeds full anime subtitle filenames (`"{entry_id}:{filename}"`) and `SubDL` /
//! `AnimeTosho` fall back to slug paths or full attachment URLs that routinely exceed 128 chars,
//! causing PostgreSQL `22001` failures after disk sidecar writes. SQLite uses
//! `run_sqlite_table_rebuild` to preserve all columns, CHECK constraints, foreign keys, and
//! indexes identically to `m0038`.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const MEDIA_SUB_SOURCE_CHECK: &str =
    "source IN ('embedded', 'sidecar', 'provider', 'manual', 'extracted')";
const MEDIA_SUB_FORMAT_CHECK: &str =
    "format IN ('srt', 'ass', 'vtt', 'pgs', 'vobsub', 'cc', 'other')";
const HISTORY_ACTION_CHECK: &str =
    "action IN ('downloaded', 'upgraded', 'synced', 'extracted', 'uploaded', 'deleted', 'blocklisted')";

const MEDIA_SUBTITLES_COLS: &str = "id, media_file_id, source, stream_index, relative_path, \
    language, format, forced, hearing_impaired, provider_type, provider_sub_id, match_score, \
    is_upgradeable, timing_synced, discovered_at";

const SUBTITLE_HISTORY_COLS: &str = "id, media_file_id, media_item_id, action, language, forced, \
    hearing_impaired, provider_type, provider_sub_id, release_name, match_score, details_json, \
    created_at";

const SUBTITLE_BLOCKLIST_COLS: &str =
    "id, media_file_id, provider_type, provider_sub_id, language, reason, created_at";

fn pk_big_id(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .big_integer()
        .not_null()
        .auto_increment()
        .primary_key()
        .take()
}
fn col_ts(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .timestamp_with_time_zone()
        .not_null()
        .take()
}
fn col_bool(col: &'static str, default: bool) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .boolean()
        .not_null()
        .default(default)
        .take()
}
fn col_int_null(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).integer().null().take()
}
fn col_big_null(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col)).big_integer().null().take()
}
fn col_big_req(col: &'static str) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .big_integer()
        .not_null()
        .take()
}
fn col_str(col: &'static str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .string_len(len)
        .not_null()
        .take()
}
fn col_str_null(col: &'static str, len: u32) -> ColumnDef {
    ColumnDef::new(Alias::new(col))
        .string_len(len)
        .null()
        .take()
}
fn fk(
    name: &'static str,
    from_tbl: &'static str,
    from_col: &'static str,
    to_tbl: &'static str,
    on_delete: ForeignKeyAction,
) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .name(name)
        .from(Alias::new(from_tbl), Alias::new(from_col))
        .to(Alias::new(to_tbl), Alias::new("id"))
        .on_delete(on_delete)
        .to_owned()
}
async fn create_idx(
    manager: &SchemaManager<'_>,
    name: &'static str,
    table: &'static str,
    cols: &[&'static str],
    unique: bool,
) -> Result<(), DbErr> {
    let mut stmt = Index::create()
        .name(name)
        .table(Alias::new(table))
        .to_owned();
    if unique {
        stmt.unique();
    }
    for col in cols {
        stmt.col(Alias::new(*col));
    }
    manager.create_index(stmt).await
}

async fn dedupe_and_truncate_for_down(
    db: &SchemaManagerConnection<'_>,
    backend: DbBackend,
) -> Result<(), DbErr> {
    let trunc_fn = match backend {
        DbBackend::Postgres => "LEFT(provider_sub_id, 128)",
        _ => "SUBSTR(provider_sub_id, 1, 128)",
    };

    // Deduplicate subtitle_blocklist collisions on (media_file_id, provider_type, truncated_id),
    // retaining the lowest id for each collision group.
    let dedupe_sql = format!(
        "DELETE FROM subtitle_blocklist WHERE id NOT IN (\
            SELECT MIN(id) FROM subtitle_blocklist \
            GROUP BY media_file_id, provider_type, {trunc_fn}\
        );"
    );
    db.execute_unprepared(&dedupe_sql).await?;

    for table in ["media_subtitles", "subtitle_history", "subtitle_blocklist"] {
        let sql = format!(
            "UPDATE {table} SET provider_sub_id = {trunc_fn} \
             WHERE provider_sub_id IS NOT NULL AND LENGTH(provider_sub_id) > 128;"
        );
        db.execute_unprepared(&sql).await?;
    }
    Ok(())
}

async fn rebuild_sqlite_subtitle_tables(
    manager: &SchemaManager<'_>,
    provider_sub_id_text: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(
        db,
        &["media_subtitles", "subtitle_history", "subtitle_blocklist"],
        || async {
            let sub_id_null = if provider_sub_id_text {
                ColumnDef::new(Alias::new("provider_sub_id"))
                    .text()
                    .null()
                    .take()
            } else {
                col_str_null("provider_sub_id", 128)
            };
            let sub_id_req = if provider_sub_id_text {
                ColumnDef::new(Alias::new("provider_sub_id"))
                    .text()
                    .not_null()
                    .take()
            } else {
                col_str("provider_sub_id", 128)
            };

            // 1. media_subtitles
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("media_subtitles_new"))
                        .col(pk_big_id("id"))
                        .col(col_big_req("media_file_id"))
                        .col(col_str("source", 16))
                        .col(col_int_null("stream_index"))
                        .col(ColumnDef::new(Alias::new("relative_path")).text().null())
                        .col(col_str("language", 16))
                        .col(col_str("format", 16))
                        .col(col_bool("forced", false))
                        .col(col_bool("hearing_impaired", false))
                        .col(col_str_null("provider_type", 32))
                        .col(sub_id_null.clone())
                        .col(col_int_null("match_score"))
                        .col(col_bool("is_upgradeable", false))
                        .col(col_bool("timing_synced", false))
                        .col(col_ts("discovered_at"))
                        .foreign_key(&mut fk(
                            "fk_media_subtitles_file",
                            "media_subtitles_new",
                            "media_file_id",
                            "media_files",
                            ForeignKeyAction::Cascade,
                        ))
                        .check(Expr::cust(MEDIA_SUB_SOURCE_CHECK))
                        .check(Expr::cust(MEDIA_SUB_FORMAT_CHECK))
                        .to_owned(),
                )
                .await?;
            db.execute_unprepared(&format!(
                "INSERT INTO media_subtitles_new ({MEDIA_SUBTITLES_COLS}) \
                 SELECT {MEDIA_SUBTITLES_COLS} FROM media_subtitles;"
            ))
            .await?;
            db.execute_unprepared("DROP TABLE media_subtitles;").await?;
            db.execute_unprepared("ALTER TABLE media_subtitles_new RENAME TO media_subtitles;")
                .await?;
            create_idx(
                manager,
                "idx_media_subtitles_file",
                "media_subtitles",
                &["media_file_id"],
                false,
            )
            .await?;
            create_idx(
                manager,
                "idx_media_subtitles_file_lang",
                "media_subtitles",
                &["media_file_id", "language", "forced"],
                false,
            )
            .await?;
            create_idx(
                manager,
                "uq_media_subtitles_embedded",
                "media_subtitles",
                &["media_file_id", "stream_index"],
                true,
            )
            .await?;
            create_idx(
                manager,
                "uq_media_subtitles_sidecar_path",
                "media_subtitles",
                &["media_file_id", "relative_path"],
                true,
            )
            .await?;

            // 2. subtitle_history
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("subtitle_history_new"))
                        .col(pk_big_id("id"))
                        .col(col_big_null("media_file_id"))
                        .col(col_big_null("media_item_id"))
                        .col(col_str("action", 32))
                        .col(col_str("language", 16))
                        .col(col_bool("forced", false))
                        .col(col_bool("hearing_impaired", false))
                        .col(col_str_null("provider_type", 32))
                        .col(sub_id_null)
                        .col(ColumnDef::new(Alias::new("release_name")).text().null())
                        .col(col_int_null("match_score"))
                        .col(
                            ColumnDef::new(Alias::new("details_json"))
                                .text()
                                .not_null()
                                .default("{}"),
                        )
                        .col(col_ts("created_at"))
                        .foreign_key(&mut fk(
                            "fk_subtitle_history_file",
                            "subtitle_history_new",
                            "media_file_id",
                            "media_files",
                            ForeignKeyAction::SetNull,
                        ))
                        .foreign_key(&mut fk(
                            "fk_subtitle_history_item",
                            "subtitle_history_new",
                            "media_item_id",
                            "media_items",
                            ForeignKeyAction::SetNull,
                        ))
                        .check(Expr::cust(HISTORY_ACTION_CHECK))
                        .to_owned(),
                )
                .await?;
            db.execute_unprepared(&format!(
                "INSERT INTO subtitle_history_new ({SUBTITLE_HISTORY_COLS}) \
                 SELECT {SUBTITLE_HISTORY_COLS} FROM subtitle_history;"
            ))
            .await?;
            db.execute_unprepared("DROP TABLE subtitle_history;")
                .await?;
            db.execute_unprepared("ALTER TABLE subtitle_history_new RENAME TO subtitle_history;")
                .await?;
            create_idx(
                manager,
                "idx_subtitle_history_created",
                "subtitle_history",
                &["created_at"],
                false,
            )
            .await?;
            create_idx(
                manager,
                "idx_subtitle_history_item",
                "subtitle_history",
                &["media_item_id"],
                false,
            )
            .await?;
            create_idx(
                manager,
                "idx_subtitle_history_file",
                "subtitle_history",
                &["media_file_id"],
                false,
            )
            .await?;

            // 3. subtitle_blocklist
            manager
                .create_table(
                    Table::create()
                        .table(Alias::new("subtitle_blocklist_new"))
                        .col(pk_big_id("id"))
                        .col(col_big_req("media_file_id"))
                        .col(col_str("provider_type", 32))
                        .col(sub_id_req)
                        .col(col_str("language", 16))
                        .col(ColumnDef::new(Alias::new("reason")).text().null())
                        .col(col_ts("created_at"))
                        .foreign_key(&mut fk(
                            "fk_subtitle_blocklist_file",
                            "subtitle_blocklist_new",
                            "media_file_id",
                            "media_files",
                            ForeignKeyAction::Cascade,
                        ))
                        .to_owned(),
                )
                .await?;
            db.execute_unprepared(&format!(
                "INSERT INTO subtitle_blocklist_new ({SUBTITLE_BLOCKLIST_COLS}) \
                 SELECT {SUBTITLE_BLOCKLIST_COLS} FROM subtitle_blocklist;"
            ))
            .await?;
            db.execute_unprepared("DROP TABLE subtitle_blocklist;")
                .await?;
            db.execute_unprepared(
                "ALTER TABLE subtitle_blocklist_new RENAME TO subtitle_blocklist;",
            )
            .await?;
            create_idx(
                manager,
                "uq_subtitle_blocklist_entry",
                "subtitle_blocklist",
                &["media_file_id", "provider_type", "provider_sub_id"],
                true,
            )
            .await?;

            Ok(())
        },
    )
    .await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                for table in ["media_subtitles", "subtitle_history", "subtitle_blocklist"] {
                    db.execute_unprepared(&format!(
                        "ALTER TABLE {table} ALTER COLUMN provider_sub_id TYPE TEXT;"
                    ))
                    .await?;
                }
            }
            DbBackend::Sqlite => {
                rebuild_sqlite_subtitle_tables(manager, true).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();
        dedupe_and_truncate_for_down(db, backend).await?;
        match backend {
            DbBackend::Postgres => {
                for table in ["media_subtitles", "subtitle_history", "subtitle_blocklist"] {
                    db.execute_unprepared(&format!(
                        "ALTER TABLE {table} ALTER COLUMN provider_sub_id TYPE VARCHAR(128);"
                    ))
                    .await?;
                }
            }
            DbBackend::Sqlite => {
                rebuild_sqlite_subtitle_tables(manager, false).await?;
            }
            _ => {}
        }
        Ok(())
    }
}
