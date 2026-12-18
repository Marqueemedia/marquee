use sea_orm_migration::{prelude::*, sea_query::Expr};

#[derive(DeriveMigrationName)]
pub struct Migration;

const MEDIA_TYPE_CHECK: &str = "media_type IN ('movie', 'series', 'anime')";
const REQUEST_STATUS_CHECK: &str = "status IN ('pending', 'approved', 'processing', 'partially_available', 'available', 'declined', 'cancelled', 'failed')";
const REQUEST_SOURCE_CHECK: &str = "source IN ('manual', 'plex_watchlist')";
const WATCHLIST_SOURCE_CHECK: &str = "source IN ('local', 'plex')";
const GRANT_EFFECT_CHECK: &str = "effect IN ('grant', 'deny')";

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

async fn create_unique_idx(
    manager: &SchemaManager<'_>,
    name: &str,
    table: impl IntoTableRef,
    cols: Vec<DynIden>,
) -> Result<(), DbErr> {
    let mut idx = Index::create();
    idx.if_not_exists().unique().name(name).table(table);
    for col in cols {
        idx.col(col);
    }
    manager.create_index(idx).await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. media_requests
        manager
            .create_table(
                Table::create()
                    .table(MediaRequests::Table)
                    .if_not_exists()
                    .col(pk_big_id(MediaRequests::Id))
                    .col(ColumnDef::new(MediaRequests::UserId).char_len(36).not_null())
                    .col(
                        ColumnDef::new(MediaRequests::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(MEDIA_TYPE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::TmdbId)
                            .integer()
                            .not_null()
                            .check(Expr::cust("tmdb_id > 0")),
                    )
                    .col(ColumnDef::new(MediaRequests::TvdbId).integer().null())
                    .col(ColumnDef::new(MediaRequests::ImdbId).string_len(32).null())
                    .col(ColumnDef::new(MediaRequests::Title).string_len(512).not_null())
                    .col(ColumnDef::new(MediaRequests::Year).integer().null())
                    .col(ColumnDef::new(MediaRequests::PosterUrl).text().null())
                    .col(
                        ColumnDef::new(MediaRequests::QualityProfileId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::TargetLibraryId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::MediaItemId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::VersionTargetId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::Status)
                            .string_len(32)
                            .not_null()
                            .check(Expr::cust(REQUEST_STATUS_CHECK)),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::Source)
                            .string_len(32)
                            .not_null()
                            .default("manual")
                            .check(Expr::cust(REQUEST_SOURCE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(MediaRequests::MonitorFutureSeasons)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(MediaRequests::Note).text().null())
                    .col(ColumnDef::new(MediaRequests::ReviewedBy).char_len(36).null())
                    .col(
                        ColumnDef::new(MediaRequests::ReviewedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(ColumnDef::new(MediaRequests::DeclineReason).text().null())
                    .col(ColumnDef::new(MediaRequests::FailureReason).text().null())
                    .col(col_ts(MediaRequests::CreatedAt))
                    .col(col_ts(MediaRequests::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_user")
                            .from(MediaRequests::Table, MediaRequests::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_profile")
                            .from(MediaRequests::Table, MediaRequests::QualityProfileId)
                            .to(QualityProfiles::Table, QualityProfiles::Id)
                            .on_delete(ForeignKeyAction::Restrict),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_library")
                            .from(MediaRequests::Table, MediaRequests::TargetLibraryId)
                            .to(Libraries::Table, Libraries::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_media_item")
                            .from(MediaRequests::Table, MediaRequests::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_version_target")
                            .from(MediaRequests::Table, MediaRequests::VersionTargetId)
                            .to(VersionTargets::Table, VersionTargets::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_requests_reviewer")
                            .from(MediaRequests::Table, MediaRequests::ReviewedBy)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        create_idx(
            manager,
            "idx_media_requests_user_type_created",
            MediaRequests::Table,
            vec![
                MediaRequests::UserId.into_iden(),
                MediaRequests::MediaType.into_iden(),
                MediaRequests::CreatedAt.into_iden(),
            ],
        )
        .await?;
        create_idx(
            manager,
            "idx_media_requests_status_created",
            MediaRequests::Table,
            vec![
                MediaRequests::Status.into_iden(),
                MediaRequests::CreatedAt.into_iden(),
            ],
        )
        .await?;
        create_idx(
            manager,
            "idx_media_requests_tmdb_profile",
            MediaRequests::Table,
            vec![
                MediaRequests::MediaType.into_iden(),
                MediaRequests::TmdbId.into_iden(),
                MediaRequests::QualityProfileId.into_iden(),
            ],
        )
        .await?;
        create_idx(
            manager,
            "idx_media_requests_target",
            MediaRequests::Table,
            vec![MediaRequests::VersionTargetId.into_iden()],
        )
        .await?;

        // 2. media_request_seasons
        manager
            .create_table(
                Table::create()
                    .table(MediaRequestSeasons::Table)
                    .if_not_exists()
                    .col(pk_big_id(MediaRequestSeasons::Id))
                    .col(
                        ColumnDef::new(MediaRequestSeasons::RequestId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaRequestSeasons::SeasonNumber)
                            .integer()
                            .not_null()
                            .check(Expr::cust("season_number >= 0")),
                    )
                    .col(
                        ColumnDef::new(MediaRequestSeasons::Status)
                            .string_len(32)
                            .not_null()
                            .check(Expr::cust(REQUEST_STATUS_CHECK)),
                    )
                    .col(col_ts(MediaRequestSeasons::CreatedAt))
                    .col(col_ts(MediaRequestSeasons::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_request_seasons_request")
                            .from(MediaRequestSeasons::Table, MediaRequestSeasons::RequestId)
                            .to(MediaRequests::Table, MediaRequests::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_unique_idx(
            manager,
            "uq_media_request_seasons_req_season",
            MediaRequestSeasons::Table,
            vec![
                MediaRequestSeasons::RequestId.into_iden(),
                MediaRequestSeasons::SeasonNumber.into_iden(),
            ],
        )
        .await?;

        // 3. role_request_profile_grants
        manager
            .create_table(
                Table::create()
                    .table(RoleRequestProfileGrants::Table)
                    .if_not_exists()
                    .col(pk_big_id(RoleRequestProfileGrants::Id))
                    .col(
                        ColumnDef::new(RoleRequestProfileGrants::RoleId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RoleRequestProfileGrants::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(MEDIA_TYPE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(RoleRequestProfileGrants::QualityProfileId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RoleRequestProfileGrants::AutoApprove)
                            .boolean()
                            .null(),
                    )
                    .col(col_ts(RoleRequestProfileGrants::CreatedAt))
                    .col(col_ts(RoleRequestProfileGrants::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_role_req_profile_grants_role")
                            .from(
                                RoleRequestProfileGrants::Table,
                                RoleRequestProfileGrants::RoleId,
                            )
                            .to(Roles::Table, Roles::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_role_req_profile_grants_profile")
                            .from(
                                RoleRequestProfileGrants::Table,
                                RoleRequestProfileGrants::QualityProfileId,
                            )
                            .to(QualityProfiles::Table, QualityProfiles::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_unique_idx(
            manager,
            "uq_role_req_profile_grants_key",
            RoleRequestProfileGrants::Table,
            vec![
                RoleRequestProfileGrants::RoleId.into_iden(),
                RoleRequestProfileGrants::MediaType.into_iden(),
                RoleRequestProfileGrants::QualityProfileId.into_iden(),
            ],
        )
        .await?;

        // 4. user_request_profile_grants
        manager
            .create_table(
                Table::create()
                    .table(UserRequestProfileGrants::Table)
                    .if_not_exists()
                    .col(pk_big_id(UserRequestProfileGrants::Id))
                    .col(
                        ColumnDef::new(UserRequestProfileGrants::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserRequestProfileGrants::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(MEDIA_TYPE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserRequestProfileGrants::QualityProfileId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserRequestProfileGrants::Effect)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(GRANT_EFFECT_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserRequestProfileGrants::AutoApprove)
                            .boolean()
                            .null(),
                    )
                    .col(col_ts(UserRequestProfileGrants::CreatedAt))
                    .col(col_ts(UserRequestProfileGrants::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_req_profile_grants_user")
                            .from(
                                UserRequestProfileGrants::Table,
                                UserRequestProfileGrants::UserId,
                            )
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_req_profile_grants_profile")
                            .from(
                                UserRequestProfileGrants::Table,
                                UserRequestProfileGrants::QualityProfileId,
                            )
                            .to(QualityProfiles::Table, QualityProfiles::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_unique_idx(
            manager,
            "uq_user_req_profile_grants_key",
            UserRequestProfileGrants::Table,
            vec![
                UserRequestProfileGrants::UserId.into_iden(),
                UserRequestProfileGrants::MediaType.into_iden(),
                UserRequestProfileGrants::QualityProfileId.into_iden(),
            ],
        )
        .await?;

        // 5. role_request_quotas
        manager
            .create_table(
                Table::create()
                    .table(RoleRequestQuotas::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RoleRequestQuotas::RoleId)
                            .big_integer()
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RoleRequestQuotas::MovieLimit)
                            .integer()
                            .null()
                            .check(Expr::cust("movie_limit IS NULL OR movie_limit >= 0")),
                    )
                    .col(
                        ColumnDef::new(RoleRequestQuotas::MovieWindowDays)
                            .integer()
                            .null()
                            .check(Expr::cust(
                                "movie_window_days IS NULL OR (movie_window_days >= 1 AND movie_window_days <= 365)",
                            )),
                    )
                    .col(
                        ColumnDef::new(RoleRequestQuotas::TvLimit)
                            .integer()
                            .null()
                            .check(Expr::cust("tv_limit IS NULL OR tv_limit >= 0")),
                    )
                    .col(
                        ColumnDef::new(RoleRequestQuotas::TvWindowDays)
                            .integer()
                            .null()
                            .check(Expr::cust(
                                "tv_window_days IS NULL OR (tv_window_days >= 1 AND tv_window_days <= 365)",
                            )),
                    )
                    .col(col_ts(RoleRequestQuotas::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_role_request_quotas_role")
                            .from(RoleRequestQuotas::Table, RoleRequestQuotas::RoleId)
                            .to(Roles::Table, Roles::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // 6. user_request_quotas
        manager
            .create_table(
                Table::create()
                    .table(UserRequestQuotas::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserRequestQuotas::UserId)
                            .char_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::MovieLimit)
                            .integer()
                            .null()
                            .check(Expr::cust("movie_limit IS NULL OR movie_limit >= 0")),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::MovieWindowDays)
                            .integer()
                            .null()
                            .check(Expr::cust(
                                "movie_window_days IS NULL OR (movie_window_days >= 1 AND movie_window_days <= 365)",
                            )),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::TvLimit)
                            .integer()
                            .null()
                            .check(Expr::cust("tv_limit IS NULL OR tv_limit >= 0")),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::TvWindowDays)
                            .integer()
                            .null()
                            .check(Expr::cust(
                                "tv_window_days IS NULL OR (tv_window_days >= 1 AND tv_window_days <= 365)",
                            )),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::PlexAutoRequestMovies)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserRequestQuotas::PlexAutoRequestTv)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(col_ts(UserRequestQuotas::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_request_quotas_user")
                            .from(UserRequestQuotas::Table, UserRequestQuotas::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // 7. user_watchlist_items
        manager
            .create_table(
                Table::create()
                    .table(UserWatchlistItems::Table)
                    .if_not_exists()
                    .col(pk_big_id(UserWatchlistItems::Id))
                    .col(
                        ColumnDef::new(UserWatchlistItems::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistItems::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(MEDIA_TYPE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistItems::TmdbId)
                            .integer()
                            .not_null()
                            .check(Expr::cust("tmdb_id > 0")),
                    )
                    .col(ColumnDef::new(UserWatchlistItems::TvdbId).integer().null())
                    .col(
                        ColumnDef::new(UserWatchlistItems::ImdbId)
                            .string_len(32)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistItems::Title)
                            .string_len(512)
                            .not_null(),
                    )
                    .col(ColumnDef::new(UserWatchlistItems::Year).integer().null())
                    .col(ColumnDef::new(UserWatchlistItems::PosterUrl).text().null())
                    .col(
                        ColumnDef::new(UserWatchlistItems::Source)
                            .string_len(16)
                            .not_null()
                            .default("local")
                            .check(Expr::cust(WATCHLIST_SOURCE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistItems::ExternalRatingKey)
                            .string_len(128)
                            .null(),
                    )
                    .col(col_ts(UserWatchlistItems::AddedAt))
                    .col(
                        ColumnDef::new(UserWatchlistItems::SyncedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_watchlist_items_user")
                            .from(UserWatchlistItems::Table, UserWatchlistItems::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        create_unique_idx(
            manager,
            "uq_user_watchlist_user_media_source",
            UserWatchlistItems::Table,
            vec![
                UserWatchlistItems::UserId.into_iden(),
                UserWatchlistItems::MediaType.into_iden(),
                UserWatchlistItems::TmdbId.into_iden(),
                UserWatchlistItems::Source.into_iden(),
            ],
        )
        .await?;
        create_idx(
            manager,
            "idx_user_watchlist_user_added",
            UserWatchlistItems::Table,
            vec![
                UserWatchlistItems::UserId.into_iden(),
                UserWatchlistItems::AddedAt.into_iden(),
            ],
        )
        .await?;

        // 8. Extend user_identities for encrypted provider tokens (Phase 4 Plex Watchlist sync)
        if !manager
            .has_column("user_identities", "access_token_enc")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .add_column(ColumnDef::new(UserIdentities::AccessTokenEnc).text().null())
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("user_identities", "token_updated_at")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .add_column(
                            ColumnDef::new(UserIdentities::TokenUpdatedAt)
                                .timestamp_with_time_zone()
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
            .has_column("user_identities", "token_updated_at")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .drop_column(UserIdentities::TokenUpdatedAt)
                        .to_owned(),
                )
                .await?;
        }
        if manager
            .has_column("user_identities", "access_token_enc")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .drop_column(UserIdentities::AccessTokenEnc)
                        .to_owned(),
                )
                .await?;
        }
        manager
            .drop_table(
                Table::drop()
                    .table(UserWatchlistItems::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(UserRequestQuotas::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(RoleRequestQuotas::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(UserRequestProfileGrants::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(RoleRequestProfileGrants::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaRequestSeasons::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaRequests::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Roles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Libraries {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum VersionTargets {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum UserIdentities {
    Table,
    AccessTokenEnc,
    TokenUpdatedAt,
}

#[derive(DeriveIden)]
enum MediaRequests {
    Table,
    Id,
    UserId,
    MediaType,
    TmdbId,
    TvdbId,
    ImdbId,
    Title,
    Year,
    PosterUrl,
    QualityProfileId,
    TargetLibraryId,
    MediaItemId,
    VersionTargetId,
    Status,
    Source,
    MonitorFutureSeasons,
    Note,
    ReviewedBy,
    ReviewedAt,
    DeclineReason,
    FailureReason,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum MediaRequestSeasons {
    Table,
    Id,
    RequestId,
    SeasonNumber,
    Status,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum RoleRequestProfileGrants {
    Table,
    Id,
    RoleId,
    MediaType,
    QualityProfileId,
    AutoApprove,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserRequestProfileGrants {
    Table,
    Id,
    UserId,
    MediaType,
    QualityProfileId,
    Effect,
    AutoApprove,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum RoleRequestQuotas {
    Table,
    RoleId,
    MovieLimit,
    MovieWindowDays,
    TvLimit,
    TvWindowDays,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserRequestQuotas {
    Table,
    UserId,
    MovieLimit,
    MovieWindowDays,
    TvLimit,
    TvWindowDays,
    PlexAutoRequestMovies,
    PlexAutoRequestTv,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserWatchlistItems {
    Table,
    Id,
    UserId,
    MediaType,
    TmdbId,
    TvdbId,
    ImdbId,
    Title,
    Year,
    PosterUrl,
    Source,
    ExternalRatingKey,
    AddedAt,
    SyncedAt,
}
