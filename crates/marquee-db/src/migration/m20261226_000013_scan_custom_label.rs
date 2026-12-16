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
    Table,
    Id,
    Name,
    MediaType,
    DefaultQualityProfileId,
    ScanQualityProfileMode,
    ScanQualityProfileId,
    ScanLabelMode,
    ScanCustomLabel,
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

async fn rebuild_sqlite_libraries(
    manager: &SchemaManager<'_>,
    include_custom: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["libraries"], || async {
        let mut create = Table::create();
        create
            .table(Alias::new("libraries_new"))
            .col(pk_big_id(Libraries::Id))
            .col(
                ColumnDef::new(Libraries::Name)
                    .string_len(128)
                    .not_null()
                    .unique_key(),
            )
            .col(ColumnDef::new(Libraries::MediaType).string_len(16).not_null())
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
                    .check(Expr::cust(if include_custom {
                        "scan_label_mode IN ('auto', 'library_name', 'default', 'custom')"
                    } else {
                        "scan_label_mode IN ('auto', 'library_name', 'default')"
                    })),
            );

        if include_custom {
            create.col(
                ColumnDef::new(Libraries::ScanCustomLabel)
                    .string_len(64)
                    .null(),
            );
        }

        create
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
            );

        manager.create_table(create.to_owned()).await?;

        if include_custom {
            db.execute_unprepared(
                r#"
                INSERT INTO libraries_new (
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    scan_label_mode, scan_custom_label,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled,
                    created_at, updated_at
                )
                SELECT
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    scan_label_mode, NULL,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled,
                    created_at, updated_at
                FROM libraries;
                DROP TABLE libraries;
                ALTER TABLE libraries_new RENAME TO libraries;
                CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);
                CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);
                "#,
            )
            .await?;
        } else {
            db.execute_unprepared(
                r#"
                INSERT INTO libraries_new (
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    scan_label_mode,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled,
                    created_at, updated_at
                )
                SELECT
                    id, name, media_type, default_quality_profile_id,
                    scan_quality_profile_mode, scan_quality_profile_id,
                    CASE
                        WHEN scan_label_mode = 'custom' THEN 'auto'
                        ELSE scan_label_mode
                    END,
                    default_monitor_preset, default_minimum_availability,
                    default_use_season_folders, monitor_on_scan, enabled,
                    created_at, updated_at
                FROM libraries;
                DROP TABLE libraries;
                ALTER TABLE libraries_new RENAME TO libraries;
                CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);
                CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);
                "#,
            )
            .await?;
        }

        Ok(())
    })
    .await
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
                              AND pg_get_constraintdef(oid) LIKE '%scan_label_mode%'
                        LOOP
                            EXECUTE format('ALTER TABLE libraries DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_scan_label_mode
                        CHECK (scan_label_mode IN ('auto', 'library_name', 'default', 'custom'));
                    "#,
                )
                .await?;
                if !manager
                    .has_column("libraries", "scan_custom_label")
                    .await?
                {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Libraries::Table)
                                .add_column(
                                    ColumnDef::new(Libraries::ScanCustomLabel)
                                        .string_len(64)
                                        .null(),
                                )
                                .to_owned(),
                        )
                        .await?;
                }
            }
            DbBackend::Sqlite => {
                if !manager
                    .has_column("libraries", "scan_custom_label")
                    .await?
                {
                    rebuild_sqlite_libraries(manager, true).await?;
                }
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
                    SET scan_label_mode = 'auto'
                    WHERE scan_label_mode = 'custom';
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'libraries'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%scan_label_mode%'
                        LOOP
                            EXECUTE format('ALTER TABLE libraries DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_scan_label_mode
                        CHECK (scan_label_mode IN ('auto', 'library_name', 'default'));
                    "#,
                )
                .await?;
                if manager
                    .has_column("libraries", "scan_custom_label")
                    .await?
                {
                    manager
                        .alter_table(
                            Table::alter()
                                .table(Libraries::Table)
                                .drop_column(Libraries::ScanCustomLabel)
                                .to_owned(),
                        )
                        .await?;
                }
            }
            DbBackend::Sqlite => {
                if manager
                    .has_column("libraries", "scan_custom_label")
                    .await?
                {
                    rebuild_sqlite_libraries(manager, false).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
