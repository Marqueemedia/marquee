use sea_orm_migration::{prelude::*, sea_query::Expr};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    TmdbRating,
    TmdbVotes,
    ImdbRating,
    ImdbVotes,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager.has_column("media_items", "tmdb_rating").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(MediaItems::Table)
                        .add_column(
                            ColumnDef::new(MediaItems::TmdbRating)
                                .double()
                                .null()
                                .check(Expr::cust(
                                    "tmdb_rating IS NULL OR (tmdb_rating >= 0 AND tmdb_rating <= 10)",
                                )),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column("media_items", "tmdb_votes").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(MediaItems::Table)
                        .add_column(
                            ColumnDef::new(MediaItems::TmdbVotes)
                                .integer()
                                .null()
                                .check(Expr::cust("tmdb_votes IS NULL OR tmdb_votes >= 0")),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column("media_items", "imdb_rating").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(MediaItems::Table)
                        .add_column(
                            ColumnDef::new(MediaItems::ImdbRating)
                                .double()
                                .null()
                                .check(Expr::cust(
                                    "imdb_rating IS NULL OR (imdb_rating >= 0 AND imdb_rating <= 10)",
                                )),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column("media_items", "imdb_votes").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(MediaItems::Table)
                        .add_column(
                            ColumnDef::new(MediaItems::ImdbVotes)
                                .integer()
                                .null()
                                .check(Expr::cust("imdb_votes IS NULL OR imdb_votes >= 0")),
                        )
                        .to_owned(),
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (col_name, col_iden) in [
            ("imdb_votes", MediaItems::ImdbVotes),
            ("imdb_rating", MediaItems::ImdbRating),
            ("tmdb_votes", MediaItems::TmdbVotes),
            ("tmdb_rating", MediaItems::TmdbRating),
        ] {
            if manager.has_column("media_items", col_name).await? {
                manager
                    .alter_table(
                        Table::alter()
                            .table(MediaItems::Table)
                            .drop_column(col_iden)
                            .to_owned(),
                    )
                    .await?;
            }
        }
        Ok(())
    }
}
