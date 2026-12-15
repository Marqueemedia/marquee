use sea_orm_migration::{prelude::*, sea_query::Expr};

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
        conn.execute_unprepared("ALTER TABLE version_targets DROP COLUMN routed_by_rule_id")
            .await?;
        conn.execute_unprepared("ALTER TABLE version_targets DROP COLUMN routing_mode")
            .await?;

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
enum VersionTargets {
    Table,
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
