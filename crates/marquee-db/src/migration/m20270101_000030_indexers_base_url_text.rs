//! Migration 0030: Widen `indexers.base_url` from `VARCHAR(512)` to `TEXT`.
//!
//! Encrypted `TorrentRss` URLs (`enc:v3:` XChaCha20-Poly1305) exceed 512 characters once plaintext
//! exceeds ~338 bytes, causing PostgreSQL `value too long` errors and aborting key rotation.
//! SQLite uses `run_sqlite_table_rebuild` while preserving all 35 columns, `UNIQUE (name)`,
//! all 3 `CHECK` constraints, `fk_indexers_download_client`, and `idx_indexers_dc`.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const INDEXERS_COLUMNS: &str = "id, name, protocol, base_url, api_key_enc, categories_json, \
    enabled, enable_rss, enable_interactive_search, enable_automatic_search, priority, \
    rate_limit_per_min, minimum_seeders, use_proxy, download_client_id, api_path, \
    additional_params, retention_days, allow_insecure_tls, total_queries, total_failures, \
    consecutive_failures, avg_response_ms, last_error, backoff_until, last_checked_at, \
    seed_ratio_limit, seed_time_limit_mins, season_pack_seed_time_mins, freeleech_mode, \
    skip_stalled_strikes, last_rss_guid, last_rss_pub_date, created_at, updated_at";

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

fn col_ts_null<T: IntoIden>(col: T) -> ColumnDef {
    ColumnDef::new(col)
        .timestamp_with_time_zone()
        .null()
        .take()
}

#[derive(DeriveIden)]
enum DownloadClients {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Indexers {
    Id,
    Name,
    Protocol,
    BaseUrl,
    ApiKeyEnc,
    CategoriesJson,
    Enabled,
    EnableRss,
    EnableInteractiveSearch,
    EnableAutomaticSearch,
    Priority,
    RateLimitPerMin,
    MinimumSeeders,
    UseProxy,
    DownloadClientId,
    ApiPath,
    AdditionalParams,
    RetentionDays,
    AllowInsecureTls,
    TotalQueries,
    TotalFailures,
    ConsecutiveFailures,
    AvgResponseMs,
    LastError,
    BackoffUntil,
    LastCheckedAt,
    SeedRatioLimit,
    SeedTimeLimitMins,
    SeasonPackSeedTimeMins,
    FreeleechMode,
    SkipStalledStrikes,
    LastRssGuid,
    LastRssPubDate,
    CreatedAt,
    UpdatedAt,
}

async fn rebuild_indexers_sqlite(
    manager: &SchemaManager<'_>,
    base_url_text: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(db, &["indexers"], || async {
        let base_url_col = if base_url_text {
            ColumnDef::new(Indexers::BaseUrl).text().not_null().take()
        } else {
            ColumnDef::new(Indexers::BaseUrl)
                .string_len(512)
                .not_null()
                .take()
        };

        manager
            .create_table(
                Table::create()
                    .table(Alias::new("indexers_new"))
                    .col(pk_big_id(Indexers::Id))
                    .col(
                        ColumnDef::new(Indexers::Name)
                            .string_len(128)
                            .not_null()
                            .unique_key(),
                    )
                    .col(ColumnDef::new(Indexers::Protocol).string_len(16).not_null())
                    .col(base_url_col)
                    .col(ColumnDef::new(Indexers::ApiKeyEnc).text().null())
                    .col(
                        ColumnDef::new(Indexers::CategoriesJson)
                            .text()
                            .not_null()
                            .default("[]"),
                    )
                    .col(
                        ColumnDef::new(Indexers::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(Indexers::EnableRss)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(Indexers::EnableInteractiveSearch)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(Indexers::EnableAutomaticSearch)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(Indexers::Priority)
                            .integer()
                            .not_null()
                            .default(25),
                    )
                    .col(
                        ColumnDef::new(Indexers::RateLimitPerMin)
                            .integer()
                            .not_null()
                            .default(60),
                    )
                    .col(
                        ColumnDef::new(Indexers::MinimumSeeders)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Indexers::UseProxy)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(Indexers::DownloadClientId).big_integer().null())
                    .col(
                        ColumnDef::new(Indexers::ApiPath)
                            .string_len(128)
                            .not_null()
                            .default("/api"),
                    )
                    .col(ColumnDef::new(Indexers::AdditionalParams).text().null())
                    .col(ColumnDef::new(Indexers::RetentionDays).integer().null())
                    .col(
                        ColumnDef::new(Indexers::AllowInsecureTls)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(Indexers::TotalQueries)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Indexers::TotalFailures)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Indexers::ConsecutiveFailures)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(Indexers::AvgResponseMs)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(Indexers::LastError).text().null())
                    .col(col_ts_null(Indexers::BackoffUntil))
                    .col(col_ts_null(Indexers::LastCheckedAt))
                    .col(ColumnDef::new(Indexers::SeedRatioLimit).double().null())
                    .col(ColumnDef::new(Indexers::SeedTimeLimitMins).integer().null())
                    .col(
                        ColumnDef::new(Indexers::SeasonPackSeedTimeMins)
                            .integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(Indexers::FreeleechMode)
                            .string_len(16)
                            .not_null()
                            .default("none"),
                    )
                    .col(
                        ColumnDef::new(Indexers::SkipStalledStrikes)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(Indexers::LastRssGuid).text().null())
                    .col(col_ts_null(Indexers::LastRssPubDate))
                    .col(col_ts(Indexers::CreatedAt))
                    .col(col_ts(Indexers::UpdatedAt))
                    .check(Expr::cust(
                        "protocol IN ('newznab', 'torznab', 'torrent_rss')",
                    ))
                    .check(Expr::cust("freeleech_mode IN ('none', 'prefer', 'only')"))
                    .check(Expr::cust(
                        "rate_limit_per_min > 0 AND minimum_seeders >= 0 AND total_queries >= 0 AND total_failures >= 0 AND consecutive_failures >= 0 AND avg_response_ms >= 0",
                    ))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_indexers_download_client")
                            .from(Alias::new("indexers_new"), Indexers::DownloadClientId)
                            .to(DownloadClients::Table, DownloadClients::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        if !base_url_text {
            // Remove indexers with >512-char base_url (and clean FK children while FKs are OFF)
            // so SQLite matches PostgreSQL's VARCHAR(512) rollback constraint.
            db.execute_unprepared(
                "DELETE FROM indexer_tags \
                 WHERE indexer_id IN (SELECT id FROM indexers WHERE LENGTH(base_url) > 512);
                 UPDATE release_profiles SET indexer_id = NULL \
                 WHERE indexer_id IN (SELECT id FROM indexers WHERE LENGTH(base_url) > 512);
                 UPDATE tracked_downloads SET indexer_id = NULL \
                 WHERE indexer_id IN (SELECT id FROM indexers WHERE LENGTH(base_url) > 512);
                 UPDATE pending_delayed_grabs SET indexer_id = NULL \
                 WHERE indexer_id IN (SELECT id FROM indexers WHERE LENGTH(base_url) > 512);
                 DELETE FROM indexers WHERE LENGTH(base_url) > 512;",
            )
            .await?;
        }
        db.execute_unprepared(&format!(
            "INSERT INTO indexers_new ({INDEXERS_COLUMNS}) SELECT {INDEXERS_COLUMNS} FROM indexers;"
        ))
        .await?;
        db.execute_unprepared("DROP TABLE indexers;").await?;
        db.execute_unprepared("ALTER TABLE indexers_new RENAME TO indexers;")
            .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_indexers_dc ON indexers (download_client_id);",
        )
        .await?;
        Ok(())
    })
    .await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared("ALTER TABLE indexers ALTER COLUMN base_url TYPE TEXT;")
                    .await?;
            }
            DbBackend::Sqlite => {
                rebuild_indexers_sqlite(manager, true).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared("DELETE FROM indexers WHERE LENGTH(base_url) > 512;")
                    .await?;
                db.execute_unprepared(
                    "ALTER TABLE indexers ALTER COLUMN base_url TYPE VARCHAR(512);",
                )
                .await?;
            }
            DbBackend::Sqlite => {
                rebuild_indexers_sqlite(manager, false).await?;
            }
            _ => {}
        }
        Ok(())
    }
}
