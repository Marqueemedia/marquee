//! Migration 0037: Add `'archived'` to `RequestStatus` CHECK constraints.
//!
//! Widens `status` CHECK constraints on `media_requests` and `media_request_seasons` identically
//! on SQLite (via `run_sqlite_table_rebuild`, recreating every FK and index including
//! `idx_media_requests_target` and `uq_media_request_seasons_req_season`) and PostgreSQL
//! (`ALTER TABLE`). `down()` normalizes `'archived'` rows to `'cancelled'` before narrowing.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend, Statement},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const MEDIA_TYPE_CHECK: &str = "media_type IN ('movie', 'series', 'anime')";
const REQUEST_SOURCE_CHECK: &str =
    "source IN ('manual', 'plex_watchlist', 'mdblist_watchlist', 'trakt_watchlist', 'import_list')";
const REQUEST_STATUS_CHECK_V1: &str = "status IN ('pending', 'approved', 'processing', 'partially_available', 'available', 'declined', 'cancelled', 'failed')";
const REQUEST_STATUS_CHECK_V2: &str = "status IN ('pending', 'approved', 'processing', 'partially_available', 'available', 'declined', 'cancelled', 'failed', 'archived')";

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

#[derive(Iden)]
enum Users {
    Table,
    Id,
}

#[derive(Iden)]
enum QualityProfiles {
    Table,
    Id,
}

#[derive(Iden)]
enum Libraries {
    Table,
    Id,
}

#[derive(Iden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(Iden)]
enum VersionTargets {
    Table,
    Id,
}

#[derive(Iden)]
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

#[derive(Iden)]
enum MediaRequestSeasons {
    Id,
    RequestId,
    SeasonNumber,
    Status,
    CreatedAt,
    UpdatedAt,
}

async fn rebuild_sqlite_tables(
    manager: &SchemaManager<'_>,
    status_check: &'static str,
    normalize_archived: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["media_requests", "media_request_seasons"], || async {
        if normalize_archived {
            db.execute_unprepared(
                "UPDATE media_requests SET status = 'cancelled' WHERE status = 'archived';",
            )
            .await?;
            db.execute_unprepared(
                "UPDATE media_request_seasons SET status = 'cancelled' WHERE status = 'archived';",
            )
            .await?;
        }

        // 1. Rebuild media_requests with updated status CHECK and ALL 4 indexes + 6 FKs.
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
                    .check(Expr::cust(status_check)),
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

        // 2. Rebuild media_request_seasons with updated status CHECK and FK + unique index.
        let create_seasons = Table::create()
            .table(Alias::new("media_request_seasons_new"))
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
                    .check(Expr::cust(status_check)),
            )
            .col(col_ts(MediaRequestSeasons::CreatedAt))
            .col(col_ts(MediaRequestSeasons::UpdatedAt))
            .foreign_key(
                ForeignKey::create()
                    .name("fk_media_request_seasons_request")
                    .from(
                        Alias::new("media_request_seasons_new"),
                        MediaRequestSeasons::RequestId,
                    )
                    .to(MediaRequests::Table, MediaRequests::Id)
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned();
        manager.create_table(create_seasons).await?;

        db.execute_unprepared(
            "INSERT INTO media_request_seasons_new (id, request_id, season_number, status, created_at, updated_at)
             SELECT id, request_id, season_number, status, created_at, updated_at
             FROM media_request_seasons;",
        )
        .await?;

        db.execute_unprepared("DROP TABLE media_request_seasons;").await?;
        db.execute_unprepared("DROP TABLE media_requests;").await?;
        db.execute_unprepared("ALTER TABLE media_requests_new RENAME TO media_requests;")
            .await?;
        db.execute_unprepared(
            "ALTER TABLE media_request_seasons_new RENAME TO media_request_seasons;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_media_requests_user_type_created ON media_requests (user_id, media_type, created_at);
             CREATE INDEX IF NOT EXISTS idx_media_requests_status_created ON media_requests (status, created_at);
             CREATE INDEX IF NOT EXISTS idx_media_requests_tmdb_profile ON media_requests (media_type, tmdb_id, quality_profile_id);
             CREATE INDEX IF NOT EXISTS idx_media_requests_target ON media_requests (version_target_id);
             CREATE UNIQUE INDEX IF NOT EXISTS uq_media_request_seasons_req_season ON media_request_seasons (request_id, season_number);",
        )
        .await?;
        Ok(())
    })
    .await
}

async fn update_pg_checks(
    manager: &SchemaManager<'_>,
    status_check: &str,
    normalize_archived: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    if normalize_archived {
        db.execute_unprepared(
            "UPDATE media_requests SET status = 'cancelled' WHERE status = 'archived';",
        )
        .await?;
        db.execute_unprepared(
            "UPDATE media_request_seasons SET status = 'cancelled' WHERE status = 'archived';",
        )
        .await?;
    }
    for (table, new_name) in [
        ("media_requests", "chk_media_requests_status"),
        ("media_request_seasons", "chk_media_request_seasons_status"),
    ] {
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Postgres,
                format!(
                    "SELECT conname FROM pg_constraint
                     WHERE conrelid = '{table}'::regclass
                       AND contype = 'c'
                       AND pg_get_constraintdef(oid) LIKE '%status%'"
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
            r#"ALTER TABLE "{table}" ADD CONSTRAINT "{new_name}" CHECK ({status_check});"#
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
                rebuild_sqlite_tables(manager, REQUEST_STATUS_CHECK_V2, false).await
            }
            DbBackend::Postgres => {
                update_pg_checks(manager, REQUEST_STATUS_CHECK_V2, false).await
            }
            _ => Ok(()),
        }
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_tables(manager, REQUEST_STATUS_CHECK_V1, true).await
            }
            DbBackend::Postgres => {
                update_pg_checks(manager, REQUEST_STATUS_CHECK_V1, true).await
            }
            _ => Ok(()),
        }
    }
}
