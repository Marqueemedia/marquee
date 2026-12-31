//! Migration 0040: Mobile device sessions and device pairing codes.
//!
//! Extends `sessions` with device metadata, rotatable refresh token hashes, and `client_kind`
//! `CHECK` constraints (rebuilt on SQLite via `run_sqlite_table_rebuild` recreating every FK and
//! index from `m0001`/`m0018`). Adds `device_pairing_codes` for web-QR and couch device-code
//! onboarding flows. `down()` preserves all existing `sessions` rows on both SQLite and PostgreSQL.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend, Statement},
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const CLIENT_KIND_CHECK: &str = "client_kind IN ('web', 'mobile_ios', 'mobile_android')";
const PAIRING_FLOW_CHECK: &str = "flow IN ('web_qr', 'device_code')";
const PAIRING_STATUS_CHECK: &str =
    "status IN ('pending', 'approved', 'claimed', 'denied', 'expired')";
const PAIRING_PLATFORM_CHECK: &str = "platform IS NULL OR platform IN ('ios', 'android')";

#[derive(Iden)]
enum Users {
    Table,
    Id,
}

#[derive(Iden)]
enum Sessions {
    Table,
    ClientKind,
    DeviceName,
    DeviceModel,
    AppVersion,
    RefreshTokenHash,
    PreviousRefreshTokenHash,
    RefreshExpiresAt,
    LastSeenAt,
}

#[derive(Iden)]
enum DevicePairingCodes {
    Table,
    Id,
    Flow,
    CodeHash,
    DeviceSecretHash,
    UserId,
    Status,
    DeviceName,
    DeviceModel,
    Platform,
    AppVersion,
    ExpiresAt,
    CreatedAt,
}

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

async fn rebuild_sqlite_sessions_up(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["sessions"], || async {
        db.execute_unprepared(&format!(
            "CREATE TABLE sessions_new (
                id CHAR(36) NOT NULL PRIMARY KEY,
                user_id CHAR(36) NOT NULL,
                token_hash VARCHAR(64) NOT NULL UNIQUE,
                user_agent TEXT NULL,
                ip_address VARCHAR(64) NULL,
                auth_provider VARCHAR(32) NULL,
                auth_subject VARCHAR(255) NULL,
                expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
                created_at TIMESTAMP WITH TIME ZONE NOT NULL,
                client_kind VARCHAR(24) NOT NULL DEFAULT 'web' CHECK ({CLIENT_KIND_CHECK}),
                device_name VARCHAR(128) NULL,
                device_model VARCHAR(128) NULL,
                app_version VARCHAR(32) NULL,
                refresh_token_hash VARCHAR(64) NULL,
                previous_refresh_token_hash VARCHAR(64) NULL,
                refresh_expires_at TIMESTAMP WITH TIME ZONE NULL,
                last_seen_at TIMESTAMP WITH TIME ZONE NULL,
                CONSTRAINT fk_sessions_user FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
            );"
        ))
        .await?;

        db.execute_unprepared(
            "INSERT INTO sessions_new (
                id, user_id, token_hash, user_agent, ip_address, auth_provider, auth_subject,
                expires_at, created_at, client_kind
            )
            SELECT
                id, user_id, token_hash, user_agent, ip_address, auth_provider, auth_subject,
                expires_at, created_at, 'web'
            FROM sessions;",
        )
        .await?;

        db.execute_unprepared("DROP TABLE sessions;").await?;
        db.execute_unprepared("ALTER TABLE sessions_new RENAME TO sessions;")
            .await?;

        db.execute_unprepared(
            "CREATE INDEX idx_sessions_user_id ON sessions (user_id);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_sessions_expires_at ON sessions (expires_at);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_sessions_refresh_token_hash ON sessions (refresh_token_hash);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_sessions_previous_refresh_token_hash ON sessions (previous_refresh_token_hash);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_sessions_refresh_expires_at ON sessions (refresh_expires_at);",
        )
        .await?;

        Ok(())
    })
    .await
}

async fn rebuild_sqlite_sessions_down(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["sessions"], || async {
        db.execute_unprepared(
            "CREATE TABLE sessions_old (
                id CHAR(36) NOT NULL PRIMARY KEY,
                user_id CHAR(36) NOT NULL,
                token_hash VARCHAR(64) NOT NULL UNIQUE,
                user_agent TEXT NULL,
                ip_address VARCHAR(64) NULL,
                auth_provider VARCHAR(32) NULL,
                auth_subject VARCHAR(255) NULL,
                expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
                created_at TIMESTAMP WITH TIME ZONE NOT NULL,
                CONSTRAINT fk_sessions_user FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
            );",
        )
        .await?;

        db.execute_unprepared(
            "INSERT INTO sessions_old (
                id, user_id, token_hash, user_agent, ip_address, auth_provider, auth_subject,
                expires_at, created_at
            )
            SELECT
                id, user_id, token_hash, user_agent, ip_address, auth_provider, auth_subject,
                expires_at, created_at
            FROM sessions;",
        )
        .await?;

        db.execute_unprepared("DROP TABLE sessions;").await?;
        db.execute_unprepared("ALTER TABLE sessions_old RENAME TO sessions;")
            .await?;

        db.execute_unprepared(
            "CREATE INDEX idx_sessions_user_id ON sessions (user_id);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_sessions_expires_at ON sessions (expires_at);",
        )
        .await?;

        Ok(())
    })
    .await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        let db = manager.get_connection();

        match backend {
            DbBackend::Sqlite => {
                if !manager.has_column("sessions", "client_kind").await? {
                    rebuild_sqlite_sessions_up(manager).await?;
                }
            }
            DbBackend::Postgres => {
                if !manager.has_column("sessions", "client_kind").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(
                                    ColumnDef::new(Sessions::ClientKind)
                                        .string_len(24)
                                        .not_null()
                                        .default("web"),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "device_name").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(ColumnDef::new(Sessions::DeviceName).string_len(128).null())
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "device_model").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(
                                    ColumnDef::new(Sessions::DeviceModel).string_len(128).null(),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "app_version").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(ColumnDef::new(Sessions::AppVersion).string_len(32).null())
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "refresh_token_hash").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(
                                    ColumnDef::new(Sessions::RefreshTokenHash).string_len(64).null(),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager
                    .has_column("sessions", "previous_refresh_token_hash")
                    .await?
                {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(
                                    ColumnDef::new(Sessions::PreviousRefreshTokenHash)
                                        .string_len(64)
                                        .null(),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "refresh_expires_at").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(col_ts_null(Sessions::RefreshExpiresAt))
                                .to_owned(),
                        )
                        .await?;
                }
                if !manager.has_column("sessions", "last_seen_at").await? {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Sessions::Table)
                                .add_column(col_ts_null(Sessions::LastSeenAt))
                                .to_owned(),
                        )
                        .await?;
                }

                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "ALTER TABLE sessions DROP CONSTRAINT IF EXISTS chk_sessions_client_kind",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    format!(
                        "ALTER TABLE sessions ADD CONSTRAINT chk_sessions_client_kind CHECK ({CLIENT_KIND_CHECK})"
                    ),
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "CREATE UNIQUE INDEX IF NOT EXISTS uq_sessions_refresh_token_hash ON sessions (refresh_token_hash)",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "CREATE INDEX IF NOT EXISTS idx_sessions_previous_refresh_token_hash ON sessions (previous_refresh_token_hash)",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "CREATE INDEX IF NOT EXISTS idx_sessions_refresh_expires_at ON sessions (refresh_expires_at)",
                ))
                .await?;
            }
            _ => return Err(DbErr::Migration("Unsupported database backend".to_string())),
        }

        // Create device_pairing_codes
        manager
            .create_table(
                Table::create()
                    .table(DevicePairingCodes::Table)
                    .if_not_exists()
                    .col(pk_big_id(DevicePairingCodes::Id))
                    .col(
                        ColumnDef::new(DevicePairingCodes::Flow)
                            .string_len(24)
                            .not_null()
                            .check(Expr::cust(PAIRING_FLOW_CHECK)),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::CodeHash)
                            .string_len(64)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::DeviceSecretHash)
                            .string_len(64)
                            .null()
                            .unique_key(),
                    )
                    .col(ColumnDef::new(DevicePairingCodes::UserId).char_len(36).null())
                    .col(
                        ColumnDef::new(DevicePairingCodes::Status)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(PAIRING_STATUS_CHECK)),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::DeviceName)
                            .string_len(128)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::DeviceModel)
                            .string_len(128)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::Platform)
                            .string_len(16)
                            .null()
                            .check(Expr::cust(PAIRING_PLATFORM_CHECK)),
                    )
                    .col(
                        ColumnDef::new(DevicePairingCodes::AppVersion)
                            .string_len(32)
                            .null(),
                    )
                    .col(col_ts(DevicePairingCodes::ExpiresAt))
                    .col(col_ts(DevicePairingCodes::CreatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_device_pairing_codes_user")
                            .from(DevicePairingCodes::Table, DevicePairingCodes::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_device_pairing_codes_user_status")
                    .table(DevicePairingCodes::Table)
                    .col(DevicePairingCodes::UserId)
                    .col(DevicePairingCodes::Status)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_device_pairing_codes_expires_at")
                    .table(DevicePairingCodes::Table)
                    .col(DevicePairingCodes::ExpiresAt)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        let db = manager.get_connection();

        manager
            .drop_table(
                Table::drop()
                    .table(DevicePairingCodes::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;

        match backend {
            DbBackend::Sqlite => {
                if manager.has_column("sessions", "client_kind").await? {
                    rebuild_sqlite_sessions_down(manager).await?;
                }
            }
            DbBackend::Postgres => {
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "DROP INDEX IF EXISTS uq_sessions_refresh_token_hash",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "DROP INDEX IF EXISTS idx_sessions_previous_refresh_token_hash",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "DROP INDEX IF EXISTS idx_sessions_refresh_expires_at",
                ))
                .await?;
                db.execute_raw(Statement::from_string(
                    DbBackend::Postgres,
                    "ALTER TABLE sessions DROP CONSTRAINT IF EXISTS chk_sessions_client_kind",
                ))
                .await?;

                for (col_name, col_iden) in [
                    ("last_seen_at", Sessions::LastSeenAt),
                    ("refresh_expires_at", Sessions::RefreshExpiresAt),
                    (
                        "previous_refresh_token_hash",
                        Sessions::PreviousRefreshTokenHash,
                    ),
                    ("refresh_token_hash", Sessions::RefreshTokenHash),
                    ("app_version", Sessions::AppVersion),
                    ("device_model", Sessions::DeviceModel),
                    ("device_name", Sessions::DeviceName),
                    ("client_kind", Sessions::ClientKind),
                ] {
                    if manager.has_column("sessions", col_name).await? {
                        manager
                            .alter_table(
                                Table::alter()
                                    .table(Sessions::Table)
                                    .drop_column(col_iden)
                                    .to_owned(),
                            )
                            .await?;
                    }
                }
            }
            _ => return Err(DbErr::Migration("Unsupported database backend".to_string())),
        }

        Ok(())
    }
}
