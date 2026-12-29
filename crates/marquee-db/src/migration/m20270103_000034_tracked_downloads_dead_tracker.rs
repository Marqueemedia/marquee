use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum TrackedDownloads {
    Table,
    FatalTrackerErrorSince,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("tracked_downloads", "fatal_tracker_error_since")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(TrackedDownloads::Table)
                        .add_column(
                            ColumnDef::new(TrackedDownloads::FatalTrackerErrorSince)
                                .timestamp_with_time_zone()
                                .null()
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
            .has_column("tracked_downloads", "fatal_tracker_error_since")
            .await?
        {
            return Ok(());
        }

        let db = manager.get_connection();
        match db.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE tracked_downloads DROP COLUMN IF EXISTS fatal_tracker_error_since;",
                )
                .await?;
            }
            DbBackend::Sqlite => {
                db.execute_unprepared(
                    "ALTER TABLE tracked_downloads DROP COLUMN fatal_tracker_error_since;",
                )
                .await?;
            }
            _ => {
                manager
                    .alter_table(
                        Table::alter()
                            .table(TrackedDownloads::Table)
                            .drop_column(TrackedDownloads::FatalTrackerErrorSince)
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}
