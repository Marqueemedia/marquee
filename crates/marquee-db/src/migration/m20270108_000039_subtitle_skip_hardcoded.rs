use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum SubtitleProfiles {
    Table,
    SkipHardcodedSubs,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("subtitle_profiles", "skip_hardcoded_subs")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(SubtitleProfiles::Table)
                        .add_column(
                            ColumnDef::new(SubtitleProfiles::SkipHardcodedSubs)
                                .boolean()
                                .not_null()
                                .default(true)
                                .to_owned(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("subtitle_profiles", "skip_hardcoded_subs")
            .await?
        {
            return Ok(());
        }

        let db = manager.get_connection();
        match db.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE subtitle_profiles DROP COLUMN IF EXISTS skip_hardcoded_subs;",
                )
                .await?;
            }
            DbBackend::Sqlite => {
                db.execute_unprepared(
                    "ALTER TABLE subtitle_profiles DROP COLUMN skip_hardcoded_subs;",
                )
                .await?;
            }
            _ => {
                manager
                    .alter_table(
                        Table::alter()
                            .table(SubtitleProfiles::Table)
                            .drop_column(SubtitleProfiles::SkipHardcodedSubs)
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}
