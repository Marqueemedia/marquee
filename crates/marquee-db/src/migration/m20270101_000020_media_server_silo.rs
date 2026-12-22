//! Migration 0020: Add `silo` media server type and optional `machine_id` column on `media_servers`.
//!
//! Widens `media_servers.server_type` CHECK constraint to `('plex', 'jellyfin', 'emby', 'silo')`
//! and adds nullable `machine_id VARCHAR(128)` (captured on Plex/Jellyfin/Emby/Silo test/save)
//! identically on both SQLite (via `run_sqlite_table_rebuild`) and PostgreSQL (`ALTER TABLE`).
//! `down()` cleans up any `'silo'` rows before narrowing the constraint back and dropping
//! `machine_id` so rollbacks succeed without constraint violations.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

fn pk_big_id<T: IntoIden>(col: T) -> ColumnDef {
    ColumnDef::new(col)
        .big_integer()
        .not_null()
        .auto_increment()
        .primary_key()
        .take()
}

fn col_ts<T: IntoIden>(col: T) -> ColumnDef {
    ColumnDef::new(col)
        .timestamp_with_time_zone()
        .not_null()
        .take()
}

fn col_ts_null<T: IntoIden>(col: T) -> ColumnDef {
    ColumnDef::new(col)
        .timestamp_with_time_zone()
        .null()
        .take()
}

#[derive(DeriveIden)]
enum MediaServers {
    Table,
    Id,
    Name,
    ServerType,
    BaseUrl,
    ApiTokenEnc,
    AllowInsecureTls,
    Enabled,
    NotifyOnImport,
    NotifyOnUpgrade,
    NotifyOnRename,
    NotifyOnDelete,
    PathMappingsJson,
    ServerName,
    ServerVersion,
    MachineId,
    LastStatus,
    LastError,
    LastSyncedAt,
    CreatedAt,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                if !manager.has_column("media_servers", "machine_id").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(MediaServers::Table)
                                .add_column(
                                    ColumnDef::new(MediaServers::MachineId)
                                        .string_len(128)
                                        .null(),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
                db.execute_unprepared(
                    r#"
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'media_servers'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%server_type%'
                        LOOP
                            EXECUTE format('ALTER TABLE media_servers DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE media_servers
                        ADD CONSTRAINT chk_media_servers_server_type
                        CHECK (server_type IN ('plex', 'jellyfin', 'emby', 'silo'));
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                let has_machine_id = manager.has_column("media_servers", "machine_id").await?;
                run_sqlite_table_rebuild(db, &["media_servers"], || async {
                    manager
                        .create_table(
                            Table::create()
                                .table(Alias::new("media_servers_new"))
                                .col(pk_big_id(MediaServers::Id))
                                .col(
                                    ColumnDef::new(MediaServers::Name)
                                        .string_len(128)
                                        .not_null()
                                        .unique_key(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerType)
                                        .string_len(16)
                                        .not_null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::BaseUrl)
                                        .string_len(512)
                                        .not_null(),
                                )
                                .col(ColumnDef::new(MediaServers::ApiTokenEnc).text().null())
                                .col(
                                    ColumnDef::new(MediaServers::AllowInsecureTls)
                                        .boolean()
                                        .not_null()
                                        .default(false),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::Enabled)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnImport)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnUpgrade)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnRename)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnDelete)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::PathMappingsJson)
                                        .text()
                                        .not_null()
                                        .default("[]"),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerName)
                                        .string_len(128)
                                        .null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerVersion)
                                        .string_len(64)
                                        .null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::MachineId)
                                        .string_len(128)
                                        .null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::LastStatus)
                                        .string_len(32)
                                        .null(),
                                )
                                .col(ColumnDef::new(MediaServers::LastError).text().null())
                                .col(col_ts_null(MediaServers::LastSyncedAt))
                                .col(col_ts(MediaServers::CreatedAt))
                                .col(col_ts(MediaServers::UpdatedAt))
                                .check(Expr::cust(
                                    "server_type IN ('plex', 'jellyfin', 'emby', 'silo')",
                                ))
                                .to_owned(),
                        )
                        .await?;

                    let machine_expr = if has_machine_id { "machine_id" } else { "NULL" };
                    db.execute_unprepared(&format!(
                        "INSERT INTO media_servers_new ( \
                            id, name, server_type, base_url, api_token_enc, allow_insecure_tls, \
                            enabled, notify_on_import, notify_on_upgrade, notify_on_rename, \
                            notify_on_delete, path_mappings_json, server_name, server_version, \
                            machine_id, last_status, last_error, last_synced_at, created_at, updated_at \
                         ) \
                         SELECT \
                            id, name, server_type, base_url, api_token_enc, allow_insecure_tls, \
                            enabled, notify_on_import, notify_on_upgrade, notify_on_rename, \
                            notify_on_delete, path_mappings_json, server_name, server_version, \
                            {machine_expr}, last_status, last_error, last_synced_at, created_at, updated_at \
                         FROM media_servers"
                    ))
                    .await?;

                    db.execute_unprepared("DROP TABLE media_servers;").await?;
                    db.execute_unprepared("ALTER TABLE media_servers_new RENAME TO media_servers;")
                        .await?;
                    Ok(())
                })
                .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared("DELETE FROM media_servers WHERE server_type = 'silo';")
                    .await?;
                db.execute_unprepared(
                    r#"
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'media_servers'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%server_type%'
                        LOOP
                            EXECUTE format('ALTER TABLE media_servers DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE media_servers
                        ADD CONSTRAINT chk_media_servers_server_type
                        CHECK (server_type IN ('plex', 'jellyfin', 'emby'));
                    "#,
                )
                .await?;
                if manager.has_column("media_servers", "machine_id").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(MediaServers::Table)
                                .drop_column(MediaServers::MachineId)
                                .to_owned(),
                        )
                        .await?;
                }
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["media_servers"], || async {
                    manager
                        .create_table(
                            Table::create()
                                .table(Alias::new("media_servers_old"))
                                .col(pk_big_id(MediaServers::Id))
                                .col(
                                    ColumnDef::new(MediaServers::Name)
                                        .string_len(128)
                                        .not_null()
                                        .unique_key(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerType)
                                        .string_len(16)
                                        .not_null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::BaseUrl)
                                        .string_len(512)
                                        .not_null(),
                                )
                                .col(ColumnDef::new(MediaServers::ApiTokenEnc).text().null())
                                .col(
                                    ColumnDef::new(MediaServers::AllowInsecureTls)
                                        .boolean()
                                        .not_null()
                                        .default(false),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::Enabled)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnImport)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnUpgrade)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnRename)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::NotifyOnDelete)
                                        .boolean()
                                        .not_null()
                                        .default(true),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::PathMappingsJson)
                                        .text()
                                        .not_null()
                                        .default("[]"),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerName)
                                        .string_len(128)
                                        .null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::ServerVersion)
                                        .string_len(64)
                                        .null(),
                                )
                                .col(
                                    ColumnDef::new(MediaServers::LastStatus)
                                        .string_len(32)
                                        .null(),
                                )
                                .col(ColumnDef::new(MediaServers::LastError).text().null())
                                .col(col_ts_null(MediaServers::LastSyncedAt))
                                .col(col_ts(MediaServers::CreatedAt))
                                .col(col_ts(MediaServers::UpdatedAt))
                                .check(Expr::cust(
                                    "server_type IN ('plex', 'jellyfin', 'emby')",
                                ))
                                .to_owned(),
                        )
                        .await?;

                    db.execute_unprepared(
                        "INSERT INTO media_servers_old ( \
                            id, name, server_type, base_url, api_token_enc, allow_insecure_tls, \
                            enabled, notify_on_import, notify_on_upgrade, notify_on_rename, \
                            notify_on_delete, path_mappings_json, server_name, server_version, \
                            last_status, last_error, last_synced_at, created_at, updated_at \
                         ) \
                         SELECT \
                            id, name, server_type, base_url, api_token_enc, allow_insecure_tls, \
                            enabled, notify_on_import, notify_on_upgrade, notify_on_rename, \
                            notify_on_delete, path_mappings_json, server_name, server_version, \
                            last_status, last_error, last_synced_at, created_at, updated_at \
                         FROM media_servers \
                         WHERE server_type != 'silo'",
                    )
                    .await?;

                    db.execute_unprepared("DROP TABLE media_servers;").await?;
                    db.execute_unprepared("ALTER TABLE media_servers_old RENAME TO media_servers;")
                        .await?;
                    Ok(())
                })
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
