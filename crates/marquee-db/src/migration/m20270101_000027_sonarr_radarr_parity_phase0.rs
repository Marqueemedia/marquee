//! Migration 0027: Sonarr/Radarr Phase 0 Parity & Optional Schema Upgrades.
//!
//! Brings Marquee's schema to full behavioral parity with Sonarr v4 / Radarr v5 on both
//! SQLite and PostgreSQL:
//! - `import_exclusions`: nullable `tmdb_id` + nullable `tvdb_id`, table `CHECK (tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL)`,
//!   and dual partial unique indexes `(media_type, tmdb_id)` / `(media_type, tvdb_id)`.
//! - `delay_profiles`: `enable_usenet`, `enable_torrent`, `media_type` (`'any' | 'movie' | 'series' | 'anime'`),
//!   and per-`media_type` unique default index `uq_delay_profiles_default_per_media_type`.
//! - `release_profiles`: `media_type` (`'any' | 'movie' | 'series' | 'anime'`).
//! - `version_targets`: `monitor_new_items` (`'all' | 'none'`).
//! - `media_files`: `indexer_flags_json` and `revision` for lossless rescoring.
//! - New join tables: `notification_channel_tags` and `media_server_tags` (83 -> 85 tables).
//!
//! `down()` cleanly reverses every schema change identically on SQLite and PostgreSQL.

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 1. import_exclusions: support TVDB-only exclusions alongside TMDB.
        match backend {
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["import_exclusions"], || async move {
                    db.execute_unprepared(
                        "CREATE TABLE import_exclusions_new (
                            id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                            media_type TEXT NOT NULL CHECK (media_type IN ('movie', 'series', 'anime')),
                            tmdb_id    INTEGER NULL,
                            tvdb_id    INTEGER NULL,
                            title      TEXT NOT NULL,
                            year       INTEGER NULL,
                            created_at TEXT NOT NULL,
                            CHECK (tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL)
                        );",
                    )
                    .await?;
                    db.execute_unprepared(
                        "INSERT INTO import_exclusions_new (id, media_type, tmdb_id, tvdb_id, title, year, created_at)
                         SELECT id, media_type, tmdb_id, NULL, title, year, created_at FROM import_exclusions;",
                    )
                    .await?;
                    db.execute_unprepared("DROP TABLE import_exclusions;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE import_exclusions_new RENAME TO import_exclusions;",
                    )
                    .await?;
                    Ok(())
                })
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared("DROP INDEX IF EXISTS uq_import_exclusions_type_tmdb;")
                    .await?;
                db.execute_unprepared(
                    "ALTER TABLE import_exclusions \
                     ALTER COLUMN tmdb_id DROP NOT NULL, \
                     ADD COLUMN tvdb_id INTEGER NULL, \
                     ADD CONSTRAINT chk_import_exclusions_external_id \
                         CHECK (tmdb_id IS NOT NULL OR tvdb_id IS NOT NULL);",
                )
                .await?;
            }
            _ => {}
        }
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_import_exclusions_media_tmdb \
             ON import_exclusions (media_type, tmdb_id) WHERE tmdb_id IS NOT NULL;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_import_exclusions_media_tvdb \
             ON import_exclusions (media_type, tvdb_id) WHERE tvdb_id IS NOT NULL;",
        )
        .await?;

        // 2. delay_profiles: enable_usenet, enable_torrent, media_type + per-media default index.
        db.execute_unprepared("DROP INDEX IF EXISTS uq_delay_profiles_single_default;")
            .await?;
        match backend {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE delay_profiles \
                     ADD COLUMN enable_usenet BOOLEAN NOT NULL DEFAULT TRUE, \
                     ADD COLUMN enable_torrent BOOLEAN NOT NULL DEFAULT TRUE, \
                     ADD COLUMN media_type TEXT NOT NULL DEFAULT 'any' \
                         CHECK (media_type IN ('any', 'movie', 'series', 'anime'));",
                )
                .await?;
            }
            _ => {
                db.execute_unprepared(
                    "ALTER TABLE delay_profiles ADD COLUMN enable_usenet BOOLEAN NOT NULL DEFAULT TRUE;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE delay_profiles ADD COLUMN enable_torrent BOOLEAN NOT NULL DEFAULT TRUE;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE delay_profiles ADD COLUMN media_type TEXT NOT NULL DEFAULT 'any' \
                     CHECK (media_type IN ('any', 'movie', 'series', 'anime'));",
                )
                .await?;
            }
        }
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_delay_profiles_default_per_media_type \
             ON delay_profiles (media_type) WHERE is_default = TRUE;",
        )
        .await?;

        // 3. release_profiles: media_type scope.
        db.execute_unprepared(
            "ALTER TABLE release_profiles ADD COLUMN media_type TEXT NOT NULL DEFAULT 'any' \
             CHECK (media_type IN ('any', 'movie', 'series', 'anime'));",
        )
        .await?;

        // 4. version_targets: monitor_new_items ('all' | 'none').
        db.execute_unprepared(
            "ALTER TABLE version_targets ADD COLUMN monitor_new_items TEXT NOT NULL DEFAULT 'all' \
             CHECK (monitor_new_items IN ('all', 'none'));",
        )
        .await?;

        // 5. media_files: indexer_flags_json and revision persistence.
        match backend {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE media_files \
                     ADD COLUMN indexer_flags_json TEXT NULL, \
                     ADD COLUMN revision TEXT NULL;",
                )
                .await?;
            }
            _ => {
                db.execute_unprepared(
                    "ALTER TABLE media_files ADD COLUMN indexer_flags_json TEXT NULL;",
                )
                .await?;
                db.execute_unprepared("ALTER TABLE media_files ADD COLUMN revision TEXT NULL;")
                    .await?;
            }
        }

        // 6. notification_channel_tags and media_server_tags join tables.
        let id_type = match backend {
            DbBackend::Postgres => "BIGINT",
            _ => "INTEGER",
        };
        db.execute_unprepared(&format!(
            "CREATE TABLE notification_channel_tags (
                channel_id {id_type} NOT NULL REFERENCES notification_channels(id) ON DELETE CASCADE,
                tag_id     {id_type} NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
                PRIMARY KEY (channel_id, tag_id)
            );"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_notification_channel_tags_tag ON notification_channel_tags (tag_id);",
        )
        .await?;

        db.execute_unprepared(&format!(
            "CREATE TABLE media_server_tags (
                media_server_id {id_type} NOT NULL REFERENCES media_servers(id) ON DELETE CASCADE,
                tag_id          {id_type} NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
                PRIMARY KEY (media_server_id, tag_id)
            );"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_media_server_tags_tag ON media_server_tags (tag_id);",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 6. Drop new tag join tables.
        db.execute_unprepared("DROP TABLE IF EXISTS media_server_tags;")
            .await?;
        db.execute_unprepared("DROP TABLE IF EXISTS notification_channel_tags;")
            .await?;

        // 5. media_files columns.
        match backend {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE media_files \
                     DROP COLUMN IF EXISTS indexer_flags_json, \
                     DROP COLUMN IF EXISTS revision;",
                )
                .await?;
            }
            _ => {
                db.execute_unprepared("ALTER TABLE media_files DROP COLUMN indexer_flags_json;")
                    .await?;
                db.execute_unprepared("ALTER TABLE media_files DROP COLUMN revision;")
                    .await?;
            }
        }

        // 4. version_targets column.
        db.execute_unprepared("ALTER TABLE version_targets DROP COLUMN monitor_new_items;")
            .await?;

        // 3. release_profiles column.
        db.execute_unprepared("ALTER TABLE release_profiles DROP COLUMN media_type;")
            .await?;

        // 2. delay_profiles columns + single global default index.
        db.execute_unprepared(
            "UPDATE delay_profiles SET is_default = FALSE \
             WHERE is_default = TRUE AND media_type <> 'any';",
        )
        .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_delay_profiles_default_per_media_type;")
            .await?;
        match backend {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE delay_profiles \
                     DROP COLUMN IF EXISTS enable_usenet, \
                     DROP COLUMN IF EXISTS enable_torrent, \
                     DROP COLUMN IF EXISTS media_type;",
                )
                .await?;
            }
            _ => {
                db.execute_unprepared("ALTER TABLE delay_profiles DROP COLUMN enable_usenet;")
                    .await?;
                db.execute_unprepared("ALTER TABLE delay_profiles DROP COLUMN enable_torrent;")
                    .await?;
                db.execute_unprepared("ALTER TABLE delay_profiles DROP COLUMN media_type;")
                    .await?;
            }
        }
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_delay_profiles_single_default \
             ON delay_profiles (is_default) WHERE is_default = TRUE;",
        )
        .await?;

        // 1. import_exclusions: restore NOT NULL tmdb_id and remove tvdb-only rows.
        db.execute_unprepared("DELETE FROM import_exclusions WHERE tmdb_id IS NULL;")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_import_exclusions_media_tvdb;")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_import_exclusions_media_tmdb;")
            .await?;
        match backend {
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["import_exclusions"], || async move {
                    db.execute_unprepared(
                        "CREATE TABLE import_exclusions_old (
                            id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                            media_type TEXT NOT NULL CHECK (media_type IN ('movie', 'series', 'anime')),
                            tmdb_id    INTEGER NOT NULL,
                            title      TEXT NOT NULL,
                            year       INTEGER NULL,
                            created_at TEXT NOT NULL
                        );",
                    )
                    .await?;
                    db.execute_unprepared(
                        "INSERT INTO import_exclusions_old (id, media_type, tmdb_id, title, year, created_at)
                         SELECT id, media_type, tmdb_id, title, year, created_at FROM import_exclusions;",
                    )
                    .await?;
                    db.execute_unprepared("DROP TABLE import_exclusions;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE import_exclusions_old RENAME TO import_exclusions;",
                    )
                    .await?;
                    Ok(())
                })
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE import_exclusions \
                     DROP CONSTRAINT IF EXISTS chk_import_exclusions_external_id, \
                     DROP COLUMN IF EXISTS tvdb_id, \
                     ALTER COLUMN tmdb_id SET NOT NULL;",
                )
                .await?;
            }
            _ => {}
        }
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_import_exclusions_type_tmdb \
             ON import_exclusions (media_type, tmdb_id);",
        )
        .await?;

        Ok(())
    }
}
