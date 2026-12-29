use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Libraries {
    Table,
    Id,
    Name,
    MediaType,
    DefaultQualityProfileId,
    DefaultDailyQualityProfileId,
    ScanQualityProfileMode,
    ScanQualityProfileId,
    ScanLabelMode,
    ScanCustomLabel,
    DefaultMonitorPreset,
    DefaultMinimumAvailability,
    DefaultUseSeasonFolders,
    MonitorOnScan,
    Enabled,
    IsDefault,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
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

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        if !manager
            .has_column("libraries", "default_daily_quality_profile_id")
            .await?
        {
            match db.get_database_backend() {
                DbBackend::Postgres => {
                    db.execute_unprepared(
                        "ALTER TABLE libraries \
                         ADD COLUMN default_daily_quality_profile_id BIGINT NULL \
                         REFERENCES quality_profiles(id) ON DELETE SET NULL",
                    )
                    .await?;
                }
                _ => {
                    db.execute_unprepared(
                        "ALTER TABLE libraries \
                         ADD COLUMN default_daily_quality_profile_id INTEGER NULL \
                         REFERENCES quality_profiles(id) ON DELETE SET NULL",
                    )
                    .await?;
                }
            }
        }

        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_libraries_default_daily_qp \
             ON libraries (default_daily_quality_profile_id)",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("DROP INDEX IF EXISTS idx_libraries_default_daily_qp")
            .await?;

        if !manager
            .has_column("libraries", "default_daily_quality_profile_id")
            .await?
        {
            return Ok(());
        }

        if db.get_database_backend() == DbBackend::Postgres {
            manager
                .alter_table(
                    Table::alter()
                        .table(Libraries::Table)
                        .drop_column(Libraries::DefaultDailyQualityProfileId)
                        .to_owned(),
                )
                .await?;
            return Ok(());
        }

        // SQLite rebuild recreating all 16 pre-m0033 columns, 5 CHECK constraints, 2 FKs, and 3 indexes.
        run_sqlite_table_rebuild(db, &["libraries"], || async {
            let create = Table::create()
                .table(Alias::new("libraries_new"))
                .col(pk_big_id(Libraries::Id))
                .col(
                    ColumnDef::new(Libraries::Name)
                        .string_len(128)
                        .not_null()
                        .unique_key(),
                )
                .col(
                    ColumnDef::new(Libraries::MediaType)
                        .string_len(16)
                        .not_null(),
                )
                .col(
                    ColumnDef::new(Libraries::DefaultQualityProfileId)
                        .big_integer()
                        .null(),
                )
                .col(
                    ColumnDef::new(Libraries::ScanQualityProfileMode)
                        .string_len(32)
                        .not_null()
                        .default("none"),
                )
                .col(
                    ColumnDef::new(Libraries::ScanQualityProfileId)
                        .big_integer()
                        .null(),
                )
                .col(
                    ColumnDef::new(Libraries::ScanLabelMode)
                        .string_len(32)
                        .not_null()
                        .default("auto")
                        .check(Expr::cust(
                            "scan_label_mode IN ('auto', 'library_name', 'default', 'custom')",
                        )),
                )
                .col(
                    ColumnDef::new(Libraries::ScanCustomLabel)
                        .string_len(64)
                        .null(),
                )
                .col(
                    ColumnDef::new(Libraries::DefaultMonitorPreset)
                        .string_len(32)
                        .not_null()
                        .default("all"),
                )
                .col(
                    ColumnDef::new(Libraries::DefaultMinimumAvailability)
                        .string_len(32)
                        .not_null()
                        .default("released"),
                )
                .col(
                    ColumnDef::new(Libraries::DefaultUseSeasonFolders)
                        .boolean()
                        .not_null()
                        .default(true),
                )
                .col(
                    ColumnDef::new(Libraries::MonitorOnScan)
                        .boolean()
                        .not_null()
                        .default(false),
                )
                .col(
                    ColumnDef::new(Libraries::Enabled)
                        .boolean()
                        .not_null()
                        .default(true),
                )
                .col(
                    ColumnDef::new(Libraries::IsDefault)
                        .boolean()
                        .not_null()
                        .default(false),
                )
                .col(col_ts(Libraries::CreatedAt))
                .col(col_ts(Libraries::UpdatedAt))
                .check(Expr::cust("media_type IN ('movie', 'series', 'anime')"))
                .check(Expr::cust(
                    "scan_quality_profile_mode IN ('none', 'library_default', 'explicit', 'best_match')",
                ))
                .check(Expr::cust(
                    "default_minimum_availability IN ('announced', 'in_cinemas', 'released')",
                ))
                .check(Expr::cust(
                    "default_monitor_preset IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none')",
                ))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_libraries_default_qp")
                        .from(Alias::new("libraries_new"), Libraries::DefaultQualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_libraries_scan_qp")
                        .from(Alias::new("libraries_new"), Libraries::ScanQualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned();

            manager.create_table(create).await?;

            db.execute_unprepared(
                r#"
                INSERT INTO libraries_new (
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    scan_label_mode, scan_custom_label,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled, is_default,
                    created_at, updated_at
                )
                SELECT
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    scan_label_mode, scan_custom_label,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled, is_default,
                    created_at, updated_at
                FROM libraries;
                DROP TABLE libraries;
                ALTER TABLE libraries_new RENAME TO libraries;
                CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);
                CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);
                CREATE UNIQUE INDEX IF NOT EXISTS uq_libraries_default_per_media_type ON libraries (media_type) WHERE is_default = TRUE;
                "#,
            )
            .await?;

            Ok(())
        })
        .await
    }
}
