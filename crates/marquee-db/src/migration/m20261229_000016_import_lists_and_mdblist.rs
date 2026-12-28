use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend, Statement},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const MEDIA_TYPE_CHECK: &str = "media_type IN ('movie', 'series', 'anime')";
const REQUEST_STATUS_CHECK: &str = "status IN ('pending', 'approved', 'processing', 'partially_available', 'available', 'declined', 'cancelled', 'failed')";
const REQUEST_SOURCE_CHECK_V1: &str = "source IN ('manual', 'plex_watchlist')";
const REQUEST_SOURCE_CHECK_V2: &str =
    "source IN ('manual', 'plex_watchlist', 'mdblist_watchlist', 'import_list')";
const WATCHLIST_SOURCE_CHECK_V1: &str = "source IN ('local', 'plex')";
const WATCHLIST_SOURCE_CHECK_V2: &str = "source IN ('local', 'plex', 'mdblist')";
const IMPORT_LIST_PROVIDER_CHECK: &str = "provider IN ('mdblist')";
const IMPORT_LIST_ACTION_CHECK: &str =
    "action IN ('browse_only', 'add_to_library', 'create_request')";
const IMPORT_LIST_MEDIA_FILTER_CHECK: &str = "media_filter IN ('all', 'movie', 'series', 'anime')";
const IMPORT_LIST_SYNC_STATUS_CHECK: &str =
    "last_sync_status IS NULL OR last_sync_status IN ('ok', 'partial', 'error')";
const RATING_SOURCE_CHECK: &str = "source IN ('rt_critics', 'rt_audience', 'metacritic', 'letterboxd', 'trakt', 'mal', 'rogerebert', 'mdblist')";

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

#[derive(DeriveIden)]
enum ImportLists {
    Table,
    Id,
    Name,
    Provider,
    Enabled,
    Action,
    MediaFilter,
    ConfigJson,
    SecretEnc,
    ShowOnDiscover,
    DiscoverSortOrder,
    TargetLibraryId,
    QualityProfileId,
    RootFolderId,
    Monitored,
    SearchOnAdd,
    MinRating,
    MinYear,
    MaxItemsPerSync,
    SyncIntervalMinutes,
    RequestUserId,
    LastSyncedAt,
    LastSyncStatus,
    LastSyncError,
    LastItemCount,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum ImportListTags {
    Table,
    ImportListId,
    TagId,
}

#[derive(DeriveIden)]
enum ImportListItems {
    Table,
    Id,
    ImportListId,
    Rank,
    MediaType,
    TmdbId,
    ImdbId,
    TvdbId,
    Title,
    Year,
    PosterUrl,
    Overview,
    VoteAverage,
    SyncedAt,
}

#[derive(DeriveIden)]
enum MediaRatings {
    Table,
    Id,
    MediaItemId,
    Source,
    Score,
    NormalizedScore,
    Votes,
    Url,
    FetchedAt,
}

#[derive(DeriveIden)]
enum Libraries {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum RootFolders {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Tags {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Users {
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
enum MediaRequests {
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
enum UserWatchlistItems {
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

async fn rebuild_sqlite_requests_and_watchlist(
    manager: &SchemaManager<'_>,
    request_source_check: &'static str,
    watchlist_source_check: &'static str,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["media_requests", "user_watchlist_items"], || async {
        // 1. Rebuild media_requests with updated source CHECK
        let create_req = Table::create()
            .table(Alias::new("media_requests_new"))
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
                    .check(Expr::cust(request_source_check)),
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
                    .from(Alias::new("media_requests_new"), MediaRequests::UserId)
                    .to(Users::Table, Users::Id)
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_requests_profile")
                    .from(
                        Alias::new("media_requests_new"),
                        MediaRequests::QualityProfileId,
                    )
                    .to(QualityProfiles::Table, QualityProfiles::Id)
                    .on_delete(ForeignKeyAction::Restrict),
            )
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_requests_library")
                    .from(
                        Alias::new("media_requests_new"),
                        MediaRequests::TargetLibraryId,
                    )
                    .to(Libraries::Table, Libraries::Id)
                    .on_delete(ForeignKeyAction::SetNull),
            )
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_requests_media_item")
                    .from(Alias::new("media_requests_new"), MediaRequests::MediaItemId)
                    .to(MediaItems::Table, MediaItems::Id)
                    .on_delete(ForeignKeyAction::SetNull),
            )
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_requests_version_target")
                    .from(
                        Alias::new("media_requests_new"),
                        MediaRequests::VersionTargetId,
                    )
                    .to(VersionTargets::Table, VersionTargets::Id)
                    .on_delete(ForeignKeyAction::SetNull),
            )
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_requests_reviewer")
                    .from(Alias::new("media_requests_new"), MediaRequests::ReviewedBy)
                    .to(Users::Table, Users::Id)
                    .on_delete(ForeignKeyAction::SetNull),
            )
            .to_owned();
        manager.create_table(create_req).await?;

        db.execute_unprepared(
            "INSERT INTO media_requests_new (
                id, user_id, media_type, tmdb_id, tvdb_id, imdb_id, title, year, poster_url,
                quality_profile_id, target_library_id, media_item_id, version_target_id,
                status, source, monitor_future_seasons, note, reviewed_by, reviewed_at,
                decline_reason, failure_reason, created_at, updated_at
             )
             SELECT
                id, user_id, media_type, tmdb_id, tvdb_id, imdb_id, title, year, poster_url,
                quality_profile_id, target_library_id, media_item_id, version_target_id,
                status, source, monitor_future_seasons, note, reviewed_by, reviewed_at,
                decline_reason, failure_reason, created_at, updated_at
             FROM media_requests;",
        )
        .await?;
        db.execute_unprepared("DROP TABLE media_requests;").await?;
        db.execute_unprepared("ALTER TABLE media_requests_new RENAME TO media_requests;")
            .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_media_requests_user_type_created ON media_requests (user_id, media_type, created_at);
             CREATE INDEX IF NOT EXISTS idx_media_requests_status_created ON media_requests (status, created_at);
             CREATE INDEX IF NOT EXISTS idx_media_requests_tmdb_profile ON media_requests (media_type, tmdb_id, quality_profile_id);
             CREATE INDEX IF NOT EXISTS idx_media_requests_target ON media_requests (version_target_id);",
        )
        .await?;

        // 2. Rebuild user_watchlist_items with updated source CHECK
        let create_wl = Table::create()
            .table(Alias::new("user_watchlist_items_new"))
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
                    .check(Expr::cust(watchlist_source_check)),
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
                    .from(
                        Alias::new("user_watchlist_items_new"),
                        UserWatchlistItems::UserId,
                    )
                    .to(Users::Table, Users::Id)
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned();
        manager.create_table(create_wl).await?;

        db.execute_unprepared(
            "INSERT INTO user_watchlist_items_new (
                id, user_id, media_type, tmdb_id, tvdb_id, imdb_id, title, year,
                poster_url, source, external_rating_key, added_at, synced_at
             )
             SELECT
                id, user_id, media_type, tmdb_id, tvdb_id, imdb_id, title, year,
                poster_url, source, external_rating_key, added_at, synced_at
             FROM user_watchlist_items;",
        )
        .await?;
        db.execute_unprepared("DROP TABLE user_watchlist_items;")
            .await?;
        db.execute_unprepared(
            "ALTER TABLE user_watchlist_items_new RENAME TO user_watchlist_items;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_watchlist_user_media_source ON user_watchlist_items (user_id, media_type, tmdb_id, source);
             CREATE INDEX IF NOT EXISTS idx_user_watchlist_user_added ON user_watchlist_items (user_id, added_at);",
        )
        .await?;

        Ok(())
    })
    .await
}

async fn update_pg_source_checks(
    manager: &SchemaManager<'_>,
    request_source_check: &'static str,
    watchlist_source_check: &'static str,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    for (table, check_sql, new_name) in [
        ("media_requests", request_source_check, "chk_media_requests_source"),
        (
            "user_watchlist_items",
            watchlist_source_check,
            "chk_user_watchlist_items_source",
        ),
    ] {
        // Drop any existing CHECK constraint referencing `source` on this table.
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT conname FROM pg_constraint
                     WHERE conrelid = '{table}'::regclass
                       AND contype = 'c'
                       AND pg_get_constraintdef(oid) LIKE '%source%'"
                ),
            ))
            .await?;
        for row in rows {
            if let Ok(conname) = row.try_get_by_index::<String>(0) {
                db.execute_unprepared(&format!(
                    r#"ALTER TABLE "{table}" DROP CONSTRAINT IF EXISTS "{conname}";"#
                ))
                .await?;
            }
        }
        db.execute_unprepared(&format!(
            r#"ALTER TABLE "{table}" ADD CONSTRAINT "{new_name}" CHECK ({check_sql});"#
        ))
        .await?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. import_lists
        manager
            .create_table(
                Table::create()
                    .table(ImportLists::Table)
                    .if_not_exists()
                    .col(pk_big_id(ImportLists::Id))
                    .col(ColumnDef::new(ImportLists::Name).string_len(128).not_null())
                    .col(
                        ColumnDef::new(ImportLists::Provider)
                            .string_len(32)
                            .not_null()
                            .check(Expr::cust(IMPORT_LIST_PROVIDER_CHECK)),
                    )
                    .col(
                        ColumnDef::new(ImportLists::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(ImportLists::Action)
                            .string_len(32)
                            .not_null()
                            .default("browse_only")
                            .check(Expr::cust(IMPORT_LIST_ACTION_CHECK)),
                    )
                    .col(
                        ColumnDef::new(ImportLists::MediaFilter)
                            .string_len(16)
                            .not_null()
                            .default("all")
                            .check(Expr::cust(IMPORT_LIST_MEDIA_FILTER_CHECK)),
                    )
                    .col(ColumnDef::new(ImportLists::ConfigJson).text().not_null())
                    .col(ColumnDef::new(ImportLists::SecretEnc).text().null())
                    .col(
                        ColumnDef::new(ImportLists::ShowOnDiscover)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(ImportLists::DiscoverSortOrder)
                            .integer()
                            .not_null()
                            .default(100),
                    )
                    .col(
                        ColumnDef::new(ImportLists::TargetLibraryId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ImportLists::QualityProfileId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ImportLists::RootFolderId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ImportLists::Monitored)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(ImportLists::SearchOnAdd)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(ImportLists::MinRating).double().null())
                    .col(ColumnDef::new(ImportLists::MinYear).integer().null())
                    .col(
                        ColumnDef::new(ImportLists::MaxItemsPerSync)
                            .integer()
                            .not_null()
                            .default(50)
                            .check(Expr::cust(
                                "max_items_per_sync >= 1 AND max_items_per_sync <= 500",
                            )),
                    )
                    .col(
                        ColumnDef::new(ImportLists::SyncIntervalMinutes)
                            .integer()
                            .not_null()
                            .default(720)
                            .check(Expr::cust("sync_interval_minutes >= 60")),
                    )
                    .col(ColumnDef::new(ImportLists::RequestUserId).char_len(36).null())
                    .col(
                        ColumnDef::new(ImportLists::LastSyncedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(ImportLists::LastSyncStatus)
                            .string_len(16)
                            .null()
                            .check(Expr::cust(IMPORT_LIST_SYNC_STATUS_CHECK)),
                    )
                    .col(ColumnDef::new(ImportLists::LastSyncError).text().null())
                    .col(
                        ColumnDef::new(ImportLists::LastItemCount)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(col_ts(ImportLists::CreatedAt))
                    .col(col_ts(ImportLists::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_lists_library")
                            .from(ImportLists::Table, ImportLists::TargetLibraryId)
                            .to(Libraries::Table, Libraries::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_lists_quality_profile")
                            .from(ImportLists::Table, ImportLists::QualityProfileId)
                            .to(QualityProfiles::Table, QualityProfiles::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_lists_root_folder")
                            .from(ImportLists::Table, ImportLists::RootFolderId)
                            .to(RootFolders::Table, RootFolders::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_lists_request_user")
                            .from(ImportLists::Table, ImportLists::RequestUserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. import_list_tags
        manager
            .create_table(
                Table::create()
                    .table(ImportListTags::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(ImportListTags::ImportListId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(ImportListTags::TagId)
                            .big_integer()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(ImportListTags::ImportListId)
                            .col(ImportListTags::TagId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_list_tags_list")
                            .from(ImportListTags::Table, ImportListTags::ImportListId)
                            .to(ImportLists::Table, ImportLists::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_list_tags_tag")
                            .from(ImportListTags::Table, ImportListTags::TagId)
                            .to(Tags::Table, Tags::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        // 3. import_list_items
        manager
            .create_table(
                Table::create()
                    .table(ImportListItems::Table)
                    .if_not_exists()
                    .col(pk_big_id(ImportListItems::Id))
                    .col(
                        ColumnDef::new(ImportListItems::ImportListId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(ColumnDef::new(ImportListItems::Rank).integer().not_null())
                    .col(
                        ColumnDef::new(ImportListItems::MediaType)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(MEDIA_TYPE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(ImportListItems::TmdbId)
                            .integer()
                            .not_null()
                            .check(Expr::cust("tmdb_id > 0")),
                    )
                    .col(ColumnDef::new(ImportListItems::ImdbId).string_len(32).null())
                    .col(ColumnDef::new(ImportListItems::TvdbId).integer().null())
                    .col(ColumnDef::new(ImportListItems::Title).string_len(512).not_null())
                    .col(ColumnDef::new(ImportListItems::Year).integer().null())
                    .col(ColumnDef::new(ImportListItems::PosterUrl).text().null())
                    .col(ColumnDef::new(ImportListItems::Overview).text().null())
                    .col(ColumnDef::new(ImportListItems::VoteAverage).double().null())
                    .col(col_ts(ImportListItems::SyncedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_import_list_items_list")
                            .from(ImportListItems::Table, ImportListItems::ImportListId)
                            .to(ImportLists::Table, ImportLists::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("uq_import_list_items_list_media")
                    .table(ImportListItems::Table)
                    .col(ImportListItems::ImportListId)
                    .col(ImportListItems::MediaType)
                    .col(ImportListItems::TmdbId)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_import_list_items_list_rank")
                    .table(ImportListItems::Table)
                    .col(ImportListItems::ImportListId)
                    .col(ImportListItems::Rank)
                    .to_owned(),
            )
            .await?;

        // 4. media_ratings
        manager
            .create_table(
                Table::create()
                    .table(MediaRatings::Table)
                    .if_not_exists()
                    .col(pk_big_id(MediaRatings::Id))
                    .col(
                        ColumnDef::new(MediaRatings::MediaItemId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaRatings::Source)
                            .string_len(32)
                            .not_null()
                            .check(Expr::cust(RATING_SOURCE_CHECK)),
                    )
                    .col(ColumnDef::new(MediaRatings::Score).double().not_null())
                    .col(
                        ColumnDef::new(MediaRatings::NormalizedScore)
                            .integer()
                            .not_null()
                            .check(Expr::cust("normalized_score >= 0 AND normalized_score <= 100")),
                    )
                    .col(
                        ColumnDef::new(MediaRatings::Votes)
                            .integer()
                            .null()
                            .check(Expr::cust("votes IS NULL OR votes >= 0")),
                    )
                    .col(ColumnDef::new(MediaRatings::Url).text().null())
                    .col(col_ts(MediaRatings::FetchedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_ratings_media_item")
                            .from(MediaRatings::Table, MediaRatings::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("uq_media_ratings_item_source")
                    .table(MediaRatings::Table)
                    .col(MediaRatings::MediaItemId)
                    .col(MediaRatings::Source)
                    .unique()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_ratings_fetched_at")
                    .table(MediaRatings::Table)
                    .col(MediaRatings::FetchedAt)
                    .to_owned(),
            )
            .await?;

        // 5. Widen source CHECK constraints on media_requests & user_watchlist_items
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_requests_and_watchlist(
                    manager,
                    REQUEST_SOURCE_CHECK_V2,
                    WATCHLIST_SOURCE_CHECK_V2,
                )
                .await?;
            }
            DbBackend::Postgres => {
                update_pg_source_checks(manager, REQUEST_SOURCE_CHECK_V2, WATCHLIST_SOURCE_CHECK_V2)
                    .await?;
            }
            _ => {}
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        // Normalize rows using m0016-only sources before narrowing CHECK constraints on both engines.
        db.execute_unprepared(
            "UPDATE media_requests SET source = 'manual' \
             WHERE source IN ('mdblist_watchlist', 'import_list');",
        )
        .await?;
        db.execute_unprepared("DELETE FROM user_watchlist_items WHERE source = 'mdblist';")
            .await?;

        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_requests_and_watchlist(
                    manager,
                    REQUEST_SOURCE_CHECK_V1,
                    WATCHLIST_SOURCE_CHECK_V1,
                )
                .await?;
            }
            DbBackend::Postgres => {
                update_pg_source_checks(manager, REQUEST_SOURCE_CHECK_V1, WATCHLIST_SOURCE_CHECK_V1)
                    .await?;
            }
            _ => {}
        }

        for tbl in [
            MediaRatings::Table.into_iden(),
            ImportListItems::Table.into_iden(),
            ImportListTags::Table.into_iden(),
            ImportLists::Table.into_iden(),
        ] {
            manager
                .drop_table(Table::drop().table(tbl).if_exists().to_owned())
                .await?;
        }
        Ok(())
    }
}
