use sea_orm_migration::{
    prelude::*,
    sea_orm::DbBackend,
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

async fn rebuild_sqlite_version_targets_without_routing(
    manager: &SchemaManager<'_>,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    manager
        .create_table(
            Table::create()
                .table(Alias::new("version_targets_new"))
                .col(pk_big_id(VersionTargets::Id))
                .col(ColumnDef::new(VersionTargets::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(VersionTargets::LibraryId).big_integer().not_null())
                .col(ColumnDef::new(VersionTargets::RootFolderId).big_integer().not_null())
                .col(ColumnDef::new(VersionTargets::Label).string_len(64).not_null())
                .col(ColumnDef::new(VersionTargets::FolderPath).string_len(512).not_null())
                .col(ColumnDef::new(VersionTargets::QualityProfileId).big_integer().null())
                .col(ColumnDef::new(VersionTargets::Monitored).boolean().not_null().default(true))
                .col(ColumnDef::new(VersionTargets::MonitorPreset).string_len(32).not_null().default("all"))
                .col(ColumnDef::new(VersionTargets::Edition).string_len(128).null())
                .col(ColumnDef::new(VersionTargets::MinimumAvailability).string_len(32).not_null().default("released"))
                .col(ColumnDef::new(VersionTargets::UseSeasonFolders).boolean().not_null().default(true))
                .col(ColumnDef::new(VersionTargets::SourceKind).string_len(32).not_null().default("manual"))
                .col(ColumnDef::new(VersionTargets::FileCount).integer().not_null().default(0))
                .col(ColumnDef::new(VersionTargets::TotalSizeBytes).big_integer().not_null().default(0))
                .col(ColumnDef::new(VersionTargets::MonitoredEpisodeCount).integer().not_null().default(0))
                .col(ColumnDef::new(VersionTargets::AvailableEpisodeCount).integer().not_null().default(0))
                .col(ColumnDef::new(VersionTargets::MissingMonitoredCount).integer().not_null().default(0))
                .col(ColumnDef::new(VersionTargets::BestResolution).string_len(32).null())
                .col(ColumnDef::new(VersionTargets::BestHdr).string_len(32).null())
                .col(ColumnDef::new(VersionTargets::CutoffMet).boolean().not_null().default(false))
                .col(col_ts_null(VersionTargets::LastSearchedAt))
                .col(col_ts(VersionTargets::CreatedAt))
                .col(col_ts(VersionTargets::UpdatedAt))
                .check(Expr::cust("minimum_availability IN ('announced', 'in_cinemas', 'released')"))
                .check(Expr::cust("source_kind IN ('manual', 'scan', 'collection', 'arr_api')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_media_item")
                        .from(Alias::new("version_targets_new"), VersionTargets::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_library")
                        .from(Alias::new("version_targets_new"), VersionTargets::LibraryId)
                        .to(Libraries::Table, Libraries::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_root_folder")
                        .from(Alias::new("version_targets_new"), VersionTargets::RootFolderId)
                        .to(RootFolders::Table, RootFolders::Id)
                        .on_delete(ForeignKeyAction::Restrict),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_quality_profile")
                        .from(Alias::new("version_targets_new"), VersionTargets::QualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;

    db.execute_unprepared(
        r#"
        INSERT INTO version_targets_new (
            id, media_item_id, library_id, root_folder_id, label, folder_path,
            quality_profile_id, monitored, monitor_preset, edition, minimum_availability,
            use_season_folders, source_kind, file_count, total_size_bytes,
            monitored_episode_count, available_episode_count, missing_monitored_count,
            best_resolution, best_hdr, cutoff_met, last_searched_at,
            created_at, updated_at
        )
        SELECT
            id, media_item_id, library_id, root_folder_id, label, folder_path,
            quality_profile_id, monitored, monitor_preset, edition, minimum_availability,
            use_season_folders, source_kind, file_count, total_size_bytes,
            monitored_episode_count, available_episode_count, missing_monitored_count,
            best_resolution, best_hdr, cutoff_met, last_searched_at,
            created_at, updated_at
        FROM version_targets;
        "#,
    )
    .await?;

    db.execute_unprepared("DROP TABLE version_targets;").await?;
    db.execute_unprepared("ALTER TABLE version_targets_new RENAME TO version_targets;")
        .await?;

    for idx_sql in [
        "CREATE INDEX IF NOT EXISTS idx_vt_library_item ON version_targets (library_id, media_item_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_media_item ON version_targets (media_item_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_root_folder ON version_targets (root_folder_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_quality_profile ON version_targets (quality_profile_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_wanted_missing ON version_targets (monitored, missing_monitored_count);",
        "CREATE INDEX IF NOT EXISTS idx_vt_wanted_cutoff ON version_targets (monitored, cutoff_met, file_count);",
    ] {
        db.execute_unprepared(idx_sql).await?;
    }

    Ok(())
}

async fn create_idx(
    manager: &SchemaManager<'_>,
    name: &str,
    table: impl IntoTableRef,
    cols: Vec<DynIden>,
) -> Result<(), DbErr> {
    let mut idx = Index::create();
    idx.if_not_exists().name(name).table(table);
    for col in cols {
        idx.col(col);
    }
    manager.create_index(idx).await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. library_routing_rules
        manager
            .create_table(
                Table::create()
                    .table(LibraryRoutingRules::Table)
                    .if_not_exists()
                    .col(pk_big_id(LibraryRoutingRules::Id))
                    .col(
                        ColumnDef::new(LibraryRoutingRules::Name)
                            .string_len(128)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::Priority)
                            .integer()
                            .not_null()
                            .default(50),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust("media_type IN ('movie', 'series', 'anime')")),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::TargetLibraryId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::TargetRootFolderId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::DefaultLabel)
                            .string_len(64)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::ConditionsJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::RelocateOnImport)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::AutoMoveOnRetag)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::ImportConflictPolicy)
                            .string_len(32)
                            .not_null()
                            .default("warn_keep_current")
                            .check(Expr::cust(
                                "import_conflict_policy IN ('warn_keep_current', 'keep_both_disambiguate', 'replace_existing')",
                            )),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRules::ApplyToUnifiedArr)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(col_ts(LibraryRoutingRules::CreatedAt))
                    .col(col_ts(LibraryRoutingRules::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrr_target_library")
                            .from(LibraryRoutingRules::Table, LibraryRoutingRules::TargetLibraryId)
                            .to(Libraries::Table, Libraries::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrr_target_root_folder")
                            .from(
                                LibraryRoutingRules::Table,
                                LibraryRoutingRules::TargetRootFolderId,
                            )
                            .to(RootFolders::Table, RootFolders::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_idx(
            manager,
            "idx_lrr_eval_order",
            LibraryRoutingRules::Table,
            vec![
                LibraryRoutingRules::Enabled.into_iden(),
                LibraryRoutingRules::MediaType.into_iden(),
                LibraryRoutingRules::Priority.into_iden(),
                LibraryRoutingRules::Id.into_iden(),
            ],
        )
        .await?;
        create_idx(
            manager,
            "idx_lrr_target_library",
            LibraryRoutingRules::Table,
            vec![LibraryRoutingRules::TargetLibraryId.into_iden()],
        )
        .await?;
        create_idx(
            manager,
            "idx_lrr_target_root_folder",
            LibraryRoutingRules::Table,
            vec![LibraryRoutingRules::TargetRootFolderId.into_iden()],
        )
        .await?;

        // 2. Normalized reference join tables
        manager
            .create_table(
                Table::create()
                    .table(LibraryRoutingRuleTags::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(LibraryRoutingRuleTags::RuleId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRuleTags::TagId)
                            .big_integer()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(LibraryRoutingRuleTags::RuleId)
                            .col(LibraryRoutingRuleTags::TagId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrt_rule")
                            .from(LibraryRoutingRuleTags::Table, LibraryRoutingRuleTags::RuleId)
                            .to(LibraryRoutingRules::Table, LibraryRoutingRules::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrt_tag")
                            .from(LibraryRoutingRuleTags::Table, LibraryRoutingRuleTags::TagId)
                            .to(Tags::Table, Tags::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        create_idx(
            manager,
            "idx_lrrt_tag_id",
            LibraryRoutingRuleTags::Table,
            vec![LibraryRoutingRuleTags::TagId.into_iden()],
        )
        .await?;

        manager
            .create_table(
                Table::create()
                    .table(LibraryRoutingRuleGenres::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(LibraryRoutingRuleGenres::RuleId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRuleGenres::GenreId)
                            .big_integer()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(LibraryRoutingRuleGenres::RuleId)
                            .col(LibraryRoutingRuleGenres::GenreId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrg_rule")
                            .from(
                                LibraryRoutingRuleGenres::Table,
                                LibraryRoutingRuleGenres::RuleId,
                            )
                            .to(LibraryRoutingRules::Table, LibraryRoutingRules::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrg_genre")
                            .from(
                                LibraryRoutingRuleGenres::Table,
                                LibraryRoutingRuleGenres::GenreId,
                            )
                            .to(Genres::Table, Genres::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        create_idx(
            manager,
            "idx_lrrg_genre_id",
            LibraryRoutingRuleGenres::Table,
            vec![LibraryRoutingRuleGenres::GenreId.into_iden()],
        )
        .await?;

        manager
            .create_table(
                Table::create()
                    .table(LibraryRoutingRuleProfiles::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(LibraryRoutingRuleProfiles::RuleId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(LibraryRoutingRuleProfiles::QualityProfileId)
                            .big_integer()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(LibraryRoutingRuleProfiles::RuleId)
                            .col(LibraryRoutingRuleProfiles::QualityProfileId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrp_rule")
                            .from(
                                LibraryRoutingRuleProfiles::Table,
                                LibraryRoutingRuleProfiles::RuleId,
                            )
                            .to(LibraryRoutingRules::Table, LibraryRoutingRules::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_lrrp_profile")
                            .from(
                                LibraryRoutingRuleProfiles::Table,
                                LibraryRoutingRuleProfiles::QualityProfileId,
                            )
                            .to(QualityProfiles::Table, QualityProfiles::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;
        create_idx(
            manager,
            "idx_lrrp_profile_id",
            LibraryRoutingRuleProfiles::Table,
            vec![LibraryRoutingRuleProfiles::QualityProfileId.into_iden()],
        )
        .await?;

        // 3. Alter version_targets using inline column-level DDL compatible with both SQLite and PostgreSQL.
        let conn = manager.get_connection();
        conn.execute_unprepared(
            "ALTER TABLE version_targets ADD COLUMN routing_mode VARCHAR(16) NOT NULL DEFAULT 'auto' CHECK (routing_mode IN ('auto', 'pinned'))",
        )
        .await?;
        conn.execute_unprepared(
            "ALTER TABLE version_targets ADD COLUMN routed_by_rule_id BIGINT NULL REFERENCES library_routing_rules(id) ON DELETE SET NULL",
        )
        .await?;

        create_idx(
            manager,
            "idx_vt_routed_by_rule",
            VersionTargets::Table,
            vec![VersionTargets::RoutedByRuleId.into_iden()],
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .if_exists()
                    .name("idx_vt_routed_by_rule")
                    .table(VersionTargets::Table)
                    .to_owned(),
            )
            .await?;

        let conn = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(conn, &["version_targets"], || async {
                    rebuild_sqlite_version_targets_without_routing(manager).await
                })
                .await?;
            }
            _ => {
                conn.execute_unprepared("ALTER TABLE version_targets DROP COLUMN routed_by_rule_id")
                    .await?;
                conn.execute_unprepared("ALTER TABLE version_targets DROP COLUMN routing_mode")
                    .await?;
            }
        }

        manager
            .drop_table(
                Table::drop()
                    .table(LibraryRoutingRuleProfiles::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(LibraryRoutingRuleGenres::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(LibraryRoutingRuleTags::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(LibraryRoutingRules::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}

#[derive(DeriveIden)]
enum LibraryRoutingRules {
    Table,
    Id,
    Name,
    Priority,
    Enabled,
    MediaType,
    TargetLibraryId,
    TargetRootFolderId,
    DefaultLabel,
    ConditionsJson,
    RelocateOnImport,
    AutoMoveOnRetag,
    ImportConflictPolicy,
    ApplyToUnifiedArr,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum LibraryRoutingRuleTags {
    Table,
    RuleId,
    TagId,
}

#[derive(DeriveIden)]
enum LibraryRoutingRuleGenres {
    Table,
    RuleId,
    GenreId,
}

#[derive(DeriveIden)]
enum LibraryRoutingRuleProfiles {
    Table,
    RuleId,
    QualityProfileId,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum VersionTargets {
    Table,
    Id,
    MediaItemId,
    LibraryId,
    RootFolderId,
    Label,
    FolderPath,
    QualityProfileId,
    Monitored,
    MonitorPreset,
    Edition,
    MinimumAvailability,
    UseSeasonFolders,
    SourceKind,
    FileCount,
    TotalSizeBytes,
    MonitoredEpisodeCount,
    AvailableEpisodeCount,
    MissingMonitoredCount,
    BestResolution,
    BestHdr,
    CutoffMet,
    LastSearchedAt,
    CreatedAt,
    UpdatedAt,
    RoutedByRuleId,
}

#[derive(DeriveIden)]
enum Libraries {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum RootFolders {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Tags {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Genres {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}
