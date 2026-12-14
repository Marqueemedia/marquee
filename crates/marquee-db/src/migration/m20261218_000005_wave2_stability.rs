use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::Statement;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 1. Add retry_count and fallback_triggered to pending_delayed_grabs (Audit 03 CRIT-1 & MED-2).
        manager
            .alter_table(
                Table::alter()
                    .table(PendingDelayedGrabs::Table)
                    .add_column(
                        ColumnDef::new(PendingDelayedGrabs::RetryCount)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(PendingDelayedGrabs::Table)
                    .add_column(
                        ColumnDef::new(PendingDelayedGrabs::FallbackTriggered)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. Deduplicate any exact duplicate (library_id, media_item_id, label) targets
        //    (keeping lowest id) before enforcing uniqueness (Audit 15 P1-2).
        //    Shared-folder multi-version siblings use distinct labels and remain allowed.
        db.execute_raw(Statement::from_string(
            backend,
            "DELETE FROM version_targets \
             WHERE id NOT IN ( \
                 SELECT MIN(id) FROM version_targets \
                 GROUP BY library_id, media_item_id, label \
             );",
        ))
        .await?;

        db.execute_raw(Statement::from_string(
            backend,
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_vt_library_media_label \
             ON version_targets (library_id, media_item_id, label);",
        ))
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        db.execute_raw(Statement::from_string(
            backend,
            "DROP INDEX IF EXISTS uq_vt_library_media_label;",
        ))
        .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(PendingDelayedGrabs::Table)
                    .drop_column(PendingDelayedGrabs::FallbackTriggered)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(PendingDelayedGrabs::Table)
                    .drop_column(PendingDelayedGrabs::RetryCount)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}

#[derive(DeriveIden)]
enum PendingDelayedGrabs {
    Table,
    RetryCount,
    FallbackTriggered,
}
