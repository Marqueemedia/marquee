use sea_orm_migration::{prelude::*, sea_query::Expr};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Libraries {
    Table,
    ScanLabelMode,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("libraries", "scan_label_mode")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(Libraries::Table)
                        .add_column(
                            ColumnDef::new(Libraries::ScanLabelMode)
                                .string_len(32)
                                .not_null()
                                .default("auto")
                                .check(Expr::cust(
                                    "scan_label_mode IN ('auto', 'library_name', 'default')",
                                )),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager
            .has_column("libraries", "scan_label_mode")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(Libraries::Table)
                        .drop_column(Libraries::ScanLabelMode)
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }
}
