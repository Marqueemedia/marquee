use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum VersionTargets {
    Table,
    PreferredLanguage,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("version_targets", "preferred_language")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(VersionTargets::Table)
                        .add_column(
                            ColumnDef::new(VersionTargets::PreferredLanguage)
                                .string_len(32)
                                .null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager
            .has_column("version_targets", "preferred_language")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(VersionTargets::Table)
                        .drop_column(VersionTargets::PreferredLanguage)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
