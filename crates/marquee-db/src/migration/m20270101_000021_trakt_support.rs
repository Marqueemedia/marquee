//! Migration 0021: Trakt import list & personal watchlist support.
//!
//! Widens CHECK constraints identically on SQLite (via `run_sqlite_table_rebuild`, recreating
//! every index and foreign key including `idx_media_requests_target`) and PostgreSQL (`ALTER TABLE`):
//! - `import_lists.provider`: `('mdblist', 'trakt')`
//! - `user_watchlist_links.provider`: `('mdblist', 'trakt')`
//! - `user_watchlist_items.source`: `('local', 'plex', 'mdblist', 'trakt')`
//! - `media_requests.source`: `('manual', 'plex_watchlist', 'mdblist_watchlist', 'trakt_watchlist', 'import_list')`
//!
//! `down()` cleans up/normalizes Trakt rows before narrowing constraints back so rollbacks never fail.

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
const REQUEST_SOURCE_CHECK_V2: &str =
    "source IN ('manual', 'plex_watchlist', 'mdblist_watchlist', 'import_list')";
const REQUEST_SOURCE_CHECK_V3: &str =
    "source IN ('manual', 'plex_watchlist', 'mdblist_watchlist', 'trakt_watchlist', 'import_list')";
const WATCHLIST_SOURCE_CHECK_V2: &str = "source IN ('local', 'plex', 'mdblist')";
const WATCHLIST_SOURCE_CHECK_V3: &str = "source IN ('local', 'plex', 'mdblist', 'trakt')";
const IMPORT_LIST_PROVIDER_CHECK_V1: &str = "provider IN ('mdblist')";
const IMPORT_LIST_PROVIDER_CHECK_V2: &str = "provider IN ('mdblist', 'trakt')";
const IMPORT_LIST_ACTION_CHECK: &str =
    "action IN ('browse_only', 'add_to_library', 'create_request')";
const IMPORT_LIST_MEDIA_FILTER_CHECK: &str = "media_filter IN ('all', 'movie', 'series', 'anime')";
const IMPORT_LIST_SYNC_STATUS_CHECK: &str =
    "last_sync_status IS NULL OR last_sync_status IN ('ok', 'partial', 'error')";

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

#[derive(DeriveIden)]
enum UserWatchlistLinks {
    Id,
    UserId,
    Provider,
    ExternalSubject,
    ExternalUsername,
    ApiKeyEnc,
    AutoRequestEnabled,
    TokenStale,
    MetadataJson,
    TokenUpdatedAt,
    LastSyncedAt,
    CreatedAt,
    UpdatedAt,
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

async fn rebuild_sqlite_tables(
    manager: &SchemaManager<'_>,
    provider_check: &'static str,
    request_source_check: &'static str,
    watchlist_source_check: &'static str,
    cleanup_trakt_rows: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(
        db,
        &[
            "import_lists",
            "media_requests",
            "user_watchlist_items",
            "user_watchlist_links",
        ],
        || async {
            if cleanup_trakt_rows {
                db.execute_unprepared(
                    "DELETE FROM import_list_items
                     WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider = 'trakt');",
                )
                .await?;
                db.execute_unprepared(
                    "DELETE FROM import_list_tags
                     WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider = 'trakt');",
                )
                .await?;
                db.execute_unprepared("DELETE FROM import_lists WHERE provider = 'trakt';")
                    .await?;
                db.execute_unprepared("DELETE FROM user_watchlist_items WHERE source = 'trakt';")
                    .await?;
                db.execute_unprepared(
                    "DELETE FROM user_watchlist_links WHERE provider = 'trakt';",
                )
                .await?;
                db.execute_unprepared(
                    "UPDATE media_requests SET source = 'manual' WHERE source = 'trakt_watchlist';",
                )
                .await?;
            }

            // 1. Rebuild import_lists with updated provider CHECK
            let create_lists = Table::create()
                .table(Alias::new("import_lists_new"))
                .col(pk_big_id(ImportLists::Id))
                .col(ColumnDef::new(ImportLists::Name).string_len(128).not_null())
                .col(
                    ColumnDef::new(ImportLists::Provider)
                        .string_len(32)
                        .not_null()
                        .check(Expr::cust(provider_check)),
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
                        .from(Alias::new("import_lists_new"), ImportLists::TargetLibraryId)
                        .to(Libraries::Table, Libraries::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_import_lists_quality_profile")
                        .from(
                            Alias::new("import_lists_new"),
                            ImportLists::QualityProfileId,
                        )
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_import_lists_root_folder")
                        .from(Alias::new("import_lists_new"), ImportLists::RootFolderId)
                        .to(RootFolders::Table, RootFolders::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_import_lists_request_user")
                        .from(Alias::new("import_lists_new"), ImportLists::RequestUserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned();
            manager.create_table(create_lists).await?;

            db.execute_unprepared(
                "INSERT INTO import_lists_new (
                    id, name, provider, enabled, action, media_filter, config_json, secret_enc,
                    show_on_discover, discover_sort_order, target_library_id, quality_profile_id,
                    root_folder_id, monitored, search_on_add, min_rating, min_year,
                    max_items_per_sync, sync_interval_minutes, request_user_id, last_synced_at,
                    last_sync_status, last_sync_error, last_item_count, created_at, updated_at
                 )
                 SELECT
                    id, name, provider, enabled, action, media_filter, config_json, secret_enc,
                    show_on_discover, discover_sort_order, target_library_id, quality_profile_id,
                    root_folder_id, monitored, search_on_add, min_rating, min_year,
                    max_items_per_sync, sync_interval_minutes, request_user_id, last_synced_at,
                    last_sync_status, last_sync_error, last_item_count, created_at, updated_at
                 FROM import_lists;",
            )
            .await?;
            db.execute_unprepared("DROP TABLE import_lists;").await?;
            db.execute_unprepared("ALTER TABLE import_lists_new RENAME TO import_lists;")
                .await?;

            // 2. Rebuild media_requests with updated source CHECK and ALL 4 indexes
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

            // 3. Rebuild user_watchlist_items with updated source CHECK and ALL 2 indexes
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

            // 4. Rebuild user_watchlist_links with updated provider CHECK and ALL 3 indexes
            let create_links = Table::create()
                .table(Alias::new("user_watchlist_links_new"))
                .col(pk_big_id(UserWatchlistLinks::Id))
                .col(
                    ColumnDef::new(UserWatchlistLinks::UserId)
                        .char_len(36)
                        .not_null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::Provider)
                        .string_len(32)
                        .not_null()
                        .check(Expr::cust(provider_check)),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::ExternalSubject)
                        .string_len(255)
                        .not_null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::ExternalUsername)
                        .string_len(128)
                        .null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::ApiKeyEnc)
                        .text()
                        .not_null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::AutoRequestEnabled)
                        .boolean()
                        .not_null()
                        .default(false),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::TokenStale)
                        .boolean()
                        .not_null()
                        .default(false),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::MetadataJson)
                        .text()
                        .null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::TokenUpdatedAt)
                        .timestamp_with_time_zone()
                        .null(),
                )
                .col(
                    ColumnDef::new(UserWatchlistLinks::LastSyncedAt)
                        .timestamp_with_time_zone()
                        .null(),
                )
                .col(col_ts(UserWatchlistLinks::CreatedAt))
                .col(col_ts(UserWatchlistLinks::UpdatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_user_watchlist_links_user")
                        .from(
                            Alias::new("user_watchlist_links_new"),
                            UserWatchlistLinks::UserId,
                        )
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned();
            manager.create_table(create_links).await?;

            db.execute_unprepared(
                "INSERT INTO user_watchlist_links_new (
                    id, user_id, provider, external_subject, external_username, api_key_enc,
                    auto_request_enabled, token_stale, metadata_json, token_updated_at,
                    last_synced_at, created_at, updated_at
                 )
                 SELECT
                    id, user_id, provider, external_subject, external_username, api_key_enc,
                    auto_request_enabled, token_stale, metadata_json, token_updated_at,
                    last_synced_at, created_at, updated_at
                 FROM user_watchlist_links;",
            )
            .await?;
            db.execute_unprepared("DROP TABLE user_watchlist_links;")
                .await?;
            db.execute_unprepared(
                "ALTER TABLE user_watchlist_links_new RENAME TO user_watchlist_links;",
            )
            .await?;
            db.execute_unprepared(
                "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_watchlist_links_user_provider ON user_watchlist_links (user_id, provider);
                 CREATE UNIQUE INDEX IF NOT EXISTS uq_user_watchlist_links_provider_subject ON user_watchlist_links (provider, external_subject);
                 CREATE INDEX IF NOT EXISTS idx_user_watchlist_links_provider ON user_watchlist_links (provider);",
            )
            .await?;

            Ok(())
        },
    )
    .await
}

async fn update_pg_checks(
    manager: &SchemaManager<'_>,
    provider_check: &'static str,
    request_source_check: &'static str,
    watchlist_source_check: &'static str,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    for (table, col_like, check_sql, new_name) in [
        (
            "import_lists",
            "%provider%",
            provider_check,
            "chk_import_lists_provider",
        ),
        (
            "user_watchlist_links",
            "%provider%",
            provider_check,
            "chk_user_watchlist_links_provider",
        ),
        (
            "media_requests",
            "%source%",
            request_source_check,
            "chk_media_requests_source",
        ),
        (
            "user_watchlist_items",
            "%source%",
            watchlist_source_check,
            "chk_user_watchlist_items_source",
        ),
    ] {
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT conname FROM pg_constraint
                     WHERE conrelid = '{table}'::regclass
                       AND contype = 'c'
                       AND pg_get_constraintdef(oid) LIKE '{col_like}'"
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
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_tables(
                    manager,
                    IMPORT_LIST_PROVIDER_CHECK_V2,
                    REQUEST_SOURCE_CHECK_V3,
                    WATCHLIST_SOURCE_CHECK_V3,
                    false,
                )
                .await?;
            }
            DbBackend::Postgres => {
                update_pg_checks(
                    manager,
                    IMPORT_LIST_PROVIDER_CHECK_V2,
                    REQUEST_SOURCE_CHECK_V3,
                    WATCHLIST_SOURCE_CHECK_V3,
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_tables(
                    manager,
                    IMPORT_LIST_PROVIDER_CHECK_V1,
                    REQUEST_SOURCE_CHECK_V2,
                    WATCHLIST_SOURCE_CHECK_V2,
                    true,
                )
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "DELETE FROM import_list_items
                     WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider = 'trakt');",
                )
                .await?;
                db.execute_unprepared(
                    "DELETE FROM import_list_tags
                     WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider = 'trakt');",
                )
                .await?;
                db.execute_unprepared("DELETE FROM import_lists WHERE provider = 'trakt';")
                    .await?;
                db.execute_unprepared("DELETE FROM user_watchlist_items WHERE source = 'trakt';")
                    .await?;
                db.execute_unprepared(
                    "DELETE FROM user_watchlist_links WHERE provider = 'trakt';",
                )
                .await?;
                db.execute_unprepared(
                    "UPDATE media_requests SET source = 'manual' WHERE source = 'trakt_watchlist';",
                )
                .await?;
                update_pg_checks(
                    manager,
                    IMPORT_LIST_PROVIDER_CHECK_V1,
                    REQUEST_SOURCE_CHECK_V2,
                    WATCHLIST_SOURCE_CHECK_V2,
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
