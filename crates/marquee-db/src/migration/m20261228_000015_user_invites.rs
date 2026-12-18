use sea_orm_migration::{prelude::*, sea_query::Expr};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(UserInvites::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserInvites::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserInvites::CodeHash)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(ColumnDef::new(UserInvites::CodeEnc).text().null())
                    .col(ColumnDef::new(UserInvites::Label).string_len(120).null())
                    .col(ColumnDef::new(UserInvites::RoleId).big_integer().not_null())
                    .col(
                        ColumnDef::new(UserInvites::AllowLocal)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(UserInvites::AllowPlex)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(UserInvites::ProfileOverridesJson)
                            .text()
                            .not_null()
                            .default("[]"),
                    )
                    .col(
                        ColumnDef::new(UserInvites::QuotaOverrideJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(UserInvites::PlexAutoRequestMovies)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserInvites::PlexAutoRequestTv)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserInvites::MaxUses)
                            .integer()
                            .null()
                            .check(Expr::cust("max_uses IS NULL OR max_uses > 0")),
                    )
                    .col(
                        ColumnDef::new(UserInvites::UsesCount)
                            .integer()
                            .not_null()
                            .default(0)
                            .check(Expr::cust("uses_count >= 0")),
                    )
                    .col(
                        ColumnDef::new(UserInvites::ExpiresAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserInvites::RevokedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserInvites::CreatedByUserId)
                            .char_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserInvites::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserInvites::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .check(Expr::cust("allow_local = TRUE OR allow_plex = TRUE"))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_invites_role")
                            .from(UserInvites::Table, UserInvites::RoleId)
                            .to(Roles::Table, Roles::Id)
                            .on_delete(ForeignKeyAction::Restrict),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_invites_created_by")
                            .from(UserInvites::Table, UserInvites::CreatedByUserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .unique()
                    .name("uq_user_invites_code_hash")
                    .table(UserInvites::Table)
                    .col(UserInvites::CodeHash)
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_user_invites_created")
                    .table(UserInvites::Table)
                    .col(UserInvites::CreatedAt)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(
                Table::drop()
                    .table(UserInvites::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum UserInvites {
    Table,
    Id,
    CodeHash,
    CodeEnc,
    Label,
    RoleId,
    AllowLocal,
    AllowPlex,
    ProfileOverridesJson,
    QuotaOverrideJson,
    PlexAutoRequestMovies,
    PlexAutoRequestTv,
    MaxUses,
    UsesCount,
    ExpiresAt,
    RevokedAt,
    CreatedByUserId,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Roles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}
