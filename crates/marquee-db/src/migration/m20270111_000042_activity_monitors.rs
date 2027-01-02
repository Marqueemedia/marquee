//! Migration 0042: Pluggable streaming activity monitors (Tracearr and Tautulli).
//!
//! Creates the `activity_monitors` table with identical SQLite and PostgreSQL `CHECK`
//! constraints, `VARCHAR(N)` bounds, unique name constraint, and enabled query index.
//! `down()` drops the table cleanly without touching any existing parent rows.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const MONITOR_TYPE_CHECK: &str = "monitor_type IN ('tracearr', 'tautulli')";

#[derive(Iden)]
enum ActivityMonitors {
    Table,
    Id,
    Name,
    MonitorType,
    BaseUrl,
    ApiTokenEnc,
    AllowInsecureTls,
    Enabled,
    ServerName,
    ServerVersion,
    LastStatus,
    LastError,
    LastCheckedAt,
    CreatedAt,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(ActivityMonitors::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ActivityMonitors::Id)
                            .big_integer()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::Name)
                            .string_len(128)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::MonitorType)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::BaseUrl)
                            .string_len(512)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::ApiTokenEnc)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::AllowInsecureTls)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::ServerName)
                            .string_len(255)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::ServerVersion)
                            .string_len(64)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::LastStatus)
                            .string_len(32)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::LastError)
                            .string_len(512)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::LastCheckedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ActivityMonitors::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .check(Expr::cust(MONITOR_TYPE_CHECK))
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_activity_monitors_enabled")
                    .table(ActivityMonitors::Table)
                    .col(ActivityMonitors::Enabled)
                    .if_not_exists()
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(ActivityMonitors::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
