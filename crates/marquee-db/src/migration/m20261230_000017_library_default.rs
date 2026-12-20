use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Libraries {
    Table,
    IsDefault,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("libraries", "is_default").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Libraries::Table)
                        .add_column(
                            ColumnDef::new(Libraries::IsDefault)
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }

        // Backfill: mark the earliest enabled library per media_type as default if none is set yet.
        manager
            .get_connection()
            .execute_unprepared(
                "UPDATE libraries \
                 SET is_default = TRUE \
                 WHERE id IN ( \
                     SELECT MIN(id) \
                     FROM libraries \
                     WHERE enabled = TRUE \
                     GROUP BY media_type \
                 ) \
                 AND NOT EXISTS ( \
                     SELECT 1 \
                     FROM libraries l2 \
                     WHERE l2.media_type = libraries.media_type \
                       AND l2.is_default = TRUE \
                 )",
            )
            .await?;

        manager
            .get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX IF NOT EXISTS uq_libraries_default_per_media_type \
                 ON libraries (media_type) \
                 WHERE is_default = TRUE",
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP INDEX IF EXISTS uq_libraries_default_per_media_type")
            .await?;

        if manager.has_column("libraries", "is_default").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Libraries::Table)
                        .drop_column(Libraries::IsDefault)
                        .to_owned(),
                )
                .await?;
        }

        Ok(())
    }
}
