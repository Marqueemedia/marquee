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
        manager
            .create_table(
                Table::create()
                    .table(People::Table)
                    .if_not_exists()
                    .col(pk_big_id(People::Id))
                    .col(
                        ColumnDef::new(People::TmdbId)
                            .integer()
                            .not_null()
                            .unique_key()
                            .check(Expr::cust("tmdb_id > 0")),
                    )
                    .col(ColumnDef::new(People::Name).string_len(256).not_null())
                    .col(
                        ColumnDef::new(People::NormalizedName)
                            .string_len(256)
                            .not_null(),
                    )
                    .col(ColumnDef::new(People::ProfileUrl).text().null())
                    .col(
                        ColumnDef::new(People::KnownForDepartment)
                            .string_len(64)
                            .null(),
                    )
                    .col(col_ts(People::UpdatedAt))
                    .to_owned(),
            )
            .await?;

        create_idx(
            manager,
            "idx_people_normalized_name",
            People::Table,
            vec![People::NormalizedName.into_iden()],
        )
        .await?;

        manager
            .create_table(
                Table::create()
                    .table(MediaItemCredits::Table)
                    .if_not_exists()
                    .col(pk_big_id(MediaItemCredits::Id))
                    .col(
                        ColumnDef::new(MediaItemCredits::MediaItemId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaItemCredits::PersonId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaItemCredits::CreditType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust("credit_type IN ('cast', 'crew')")),
                    )
                    .col(
                        ColumnDef::new(MediaItemCredits::Department)
                            .string_len(64)
                            .null(),
                    )
                    .col(ColumnDef::new(MediaItemCredits::Job).string_len(128).null())
                    .col(
                        ColumnDef::new(MediaItemCredits::CharacterName)
                            .string_len(256)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaItemCredits::BillingOrder)
                            .integer()
                            .not_null()
                            .default(0)
                            .check(Expr::cust("billing_order >= 0")),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_item_credits_item")
                            .from(MediaItemCredits::Table, MediaItemCredits::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_item_credits_person")
                            .from(MediaItemCredits::Table, MediaItemCredits::PersonId)
                            .to(People::Table, People::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_idx(
            manager,
            "idx_media_item_credits_item_order",
            MediaItemCredits::Table,
            vec![
                MediaItemCredits::MediaItemId.into_iden(),
                MediaItemCredits::CreditType.into_iden(),
                MediaItemCredits::BillingOrder.into_iden(),
            ],
        )
        .await?;

        create_idx(
            manager,
            "idx_media_item_credits_person",
            MediaItemCredits::Table,
            vec![
                MediaItemCredits::PersonId.into_iden(),
                MediaItemCredits::CreditType.into_iden(),
            ],
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(MediaItemCredits::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(People::Table).if_exists().to_owned())
            .await?;
        Ok(())
    }
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum People {
    Table,
    Id,
    TmdbId,
    Name,
    NormalizedName,
    ProfileUrl,
    KnownForDepartment,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum MediaItemCredits {
    Table,
    Id,
    MediaItemId,
    PersonId,
    CreditType,
    Department,
    Job,
    CharacterName,
    BillingOrder,
}
