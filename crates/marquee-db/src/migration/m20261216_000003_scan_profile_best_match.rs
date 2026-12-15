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

#[derive(DeriveIden)]
enum Libraries {
    Id,
    Name,
    MediaType,
    DefaultQualityProfileId,
    ScanQualityProfileMode,
    ScanQualityProfileId,
    DefaultMonitorPreset,
    DefaultMinimumAvailability,
    DefaultUseSeasonFolders,
    MonitorOnScan,
    Enabled,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    r#"
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'libraries'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%scan_quality_profile_mode%'
                        LOOP
                            EXECUTE format('ALTER TABLE libraries DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_scan_quality_profile_mode
                        CHECK (scan_quality_profile_mode IN ('none', 'library_default', 'explicit', 'best_match'));
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["libraries"], || async {
                    manager
                        .create_table(
                            Table::create()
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
                                .col(col_ts(Libraries::CreatedAt))
                                .col(col_ts(Libraries::UpdatedAt))
                                .check(Expr::cust(
                                    "media_type IN ('movie', 'series', 'anime')",
                                ))
                                .check(Expr::cust(
                                    "scan_quality_profile_mode IN ('none', 'library_default', 'explicit', 'best_match')",
                                ))
                                .foreign_key(
                                    ForeignKey::create()
                                        .name("fk_libraries_default_qp")
                                        .from(
                                            Alias::new("libraries_new"),
                                            Libraries::DefaultQualityProfileId,
                                        )
                                        .to(QualityProfiles::Table, QualityProfiles::Id)
                                        .on_delete(ForeignKeyAction::SetNull),
                                )
                                .foreign_key(
                                    ForeignKey::create()
                                        .name("fk_libraries_scan_qp")
                                        .from(
                                            Alias::new("libraries_new"),
                                            Libraries::ScanQualityProfileId,
                                        )
                                        .to(QualityProfiles::Table, QualityProfiles::Id)
                                        .on_delete(ForeignKeyAction::SetNull),
                                )
                                .to_owned(),
                        )
                        .await?;

                    db.execute_unprepared(
                        r#"
                        INSERT INTO libraries_new (
                            id, name, media_type, default_quality_profile_id,
                            scan_quality_profile_mode, scan_quality_profile_id,
                            default_monitor_preset, default_minimum_availability,
                            default_use_season_folders, monitor_on_scan, enabled,
                            created_at, updated_at
                        )
                        SELECT
                            id, name, media_type, default_quality_profile_id,
                            scan_quality_profile_mode, scan_quality_profile_id,
                            default_monitor_preset, default_minimum_availability,
                            default_use_season_folders, monitor_on_scan, enabled,
                            created_at, updated_at
                        FROM libraries;
                        "#,
                    )
                    .await?;

                    db.execute_unprepared("DROP TABLE libraries;").await?;
                    db.execute_unprepared("ALTER TABLE libraries_new RENAME TO libraries;")
                        .await?;
                    db.execute_unprepared(
                        "CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);",
                    )
                    .await?;
                    db.execute_unprepared(
                        "CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);",
                    )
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
                db.execute_unprepared(
                    r#"
                    UPDATE libraries
                    SET scan_quality_profile_mode = 'none'
                    WHERE scan_quality_profile_mode = 'best_match';

                    ALTER TABLE libraries
                        DROP CONSTRAINT IF EXISTS chk_libraries_scan_quality_profile_mode;

                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_scan_quality_profile_mode
                        CHECK (scan_quality_profile_mode IN ('none', 'library_default', 'explicit'));
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["libraries"], || async {
                    manager
                        .create_table(
                            Table::create()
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
                                .col(col_ts(Libraries::CreatedAt))
                                .col(col_ts(Libraries::UpdatedAt))
                                .check(Expr::cust(
                                    "media_type IN ('movie', 'series', 'anime')",
                                ))
                                .check(Expr::cust(
                                    "scan_quality_profile_mode IN ('none', 'library_default', 'explicit')",
                                ))
                                .foreign_key(
                                    ForeignKey::create()
                                        .name("fk_libraries_default_qp")
                                        .from(
                                            Alias::new("libraries_new"),
                                            Libraries::DefaultQualityProfileId,
                                        )
                                        .to(QualityProfiles::Table, QualityProfiles::Id)
                                        .on_delete(ForeignKeyAction::SetNull),
                                )
                                .foreign_key(
                                    ForeignKey::create()
                                        .name("fk_libraries_scan_qp")
                                        .from(
                                            Alias::new("libraries_new"),
                                            Libraries::ScanQualityProfileId,
                                        )
                                        .to(QualityProfiles::Table, QualityProfiles::Id)
                                        .on_delete(ForeignKeyAction::SetNull),
                                )
                                .to_owned(),
                        )
                        .await?;

                    db.execute_unprepared(
                        r#"
                        INSERT INTO libraries_new (
                            id, name, media_type, default_quality_profile_id,
                            scan_quality_profile_mode, scan_quality_profile_id,
                            default_monitor_preset, default_minimum_availability,
                            default_use_season_folders, monitor_on_scan, enabled,
                            created_at, updated_at
                        )
                        SELECT
                            id, name, media_type, default_quality_profile_id,
                            CASE
                                WHEN scan_quality_profile_mode = 'best_match' THEN 'none'
                                ELSE scan_quality_profile_mode
                            END,
                            scan_quality_profile_id,
                            default_monitor_preset, default_minimum_availability,
                            default_use_season_folders, monitor_on_scan, enabled,
                            created_at, updated_at
                        FROM libraries;
                        "#,
                    )
                    .await?;

                    db.execute_unprepared("DROP TABLE libraries;").await?;
                    db.execute_unprepared("ALTER TABLE libraries_new RENAME TO libraries;")
                        .await?;
                    db.execute_unprepared(
                        "CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);",
                    )
                    .await?;
                    db.execute_unprepared(
                        "CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);",
                    )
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
