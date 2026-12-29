//! Migration 0028: Sonarr/Radarr Track A Feature Parity.
//!
//! Dual SQLite + PostgreSQL schema changes:
//! - `quality_definitions`: add `media_type` (`'movie' | 'series'`) and replace `UNIQUE(quality_name)`
//!   with named unique index `uq_quality_definitions_media_quality (media_type, quality_name)`.
//! - `quality_profile_items`: add nullable `preferred_mb_per_min` (`DOUBLE PRECISION`).
//! - `quality_profiles`: add `language` (`TEXT NOT NULL DEFAULT 'any'`).
//! - `download_clients`: add `options_json` (`TEXT NOT NULL DEFAULT '{}'`).
//! - `import_lists`: add `sync_level` (`'disabled' | 'log_only' | 'unmonitor' | 'remove_and_keep_files'`).
//! - New table `import_list_managed_targets` (85 -> 86 tables) for provenance-safe `sync_level` actions.
//!
//! `down()` cleanly reverses every change on both SQLite and PostgreSQL.

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 1. quality_definitions: split per media_type ('movie' | 'series').
        match backend {
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["quality_definitions"], || async move {
                    db.execute_unprepared(
                        "CREATE TABLE quality_definitions_new (
                            id                   INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                            media_type           TEXT NOT NULL DEFAULT 'movie'
                                CHECK (media_type IN ('movie', 'series')),
                            quality_name         TEXT NOT NULL,
                            title                TEXT NOT NULL,
                            min_mb_per_min       DOUBLE PRECISION NOT NULL,
                            max_mb_per_min       DOUBLE PRECISION NULL,
                            preferred_mb_per_min DOUBLE PRECISION NULL,
                            CHECK (
                                min_mb_per_min >= 0
                                AND (max_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min)
                                AND (preferred_mb_per_min IS NULL OR preferred_mb_per_min >= 0)
                            )
                        );",
                    )
                    .await?;
                    db.execute_unprepared(
                        "INSERT INTO quality_definitions_new \
                         (id, media_type, quality_name, title, min_mb_per_min, max_mb_per_min, preferred_mb_per_min) \
                         SELECT id, 'movie', quality_name, title, min_mb_per_min, max_mb_per_min, preferred_mb_per_min \
                         FROM quality_definitions;",
                    )
                    .await?;
                    db.execute_unprepared("DROP TABLE quality_definitions;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE quality_definitions_new RENAME TO quality_definitions;",
                    )
                    .await?;
                    Ok(())
                })
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE quality_definitions \
                     DROP CONSTRAINT IF EXISTS quality_definitions_quality_name_key;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE quality_definitions \
                     ADD COLUMN media_type TEXT NOT NULL DEFAULT 'movie' \
                     CHECK (media_type IN ('movie', 'series'));",
                )
                .await?;
            }
            _ => {}
        }
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_quality_definitions_media_quality \
             ON quality_definitions (media_type, quality_name);",
        )
        .await?;

        // 2. quality_profile_items: preferred_mb_per_min.
        db.execute_unprepared(
            "ALTER TABLE quality_profile_items ADD COLUMN preferred_mb_per_min DOUBLE PRECISION NULL;",
        )
        .await?;

        // 3. quality_profiles: advanced language filter.
        db.execute_unprepared(
            "ALTER TABLE quality_profiles ADD COLUMN language TEXT NOT NULL DEFAULT 'any';",
        )
        .await?;

        // 4. download_clients: typed options JSON.
        db.execute_unprepared(
            "ALTER TABLE download_clients ADD COLUMN options_json TEXT NOT NULL DEFAULT '{}';",
        )
        .await?;

        // 5. import_lists: sync_level ('disabled' | 'log_only' | 'unmonitor' | 'remove_and_keep_files').
        db.execute_unprepared(
            "ALTER TABLE import_lists ADD COLUMN sync_level TEXT NOT NULL DEFAULT 'disabled' \
             CHECK (sync_level IN ('disabled', 'log_only', 'unmonitor', 'remove_and_keep_files'));",
        )
        .await?;

        // 6. import_list_managed_targets provenance table (85 -> 86 tables).
        let (id_type, ts_type) = match backend {
            DbBackend::Postgres => ("BIGINT", "TIMESTAMPTZ"),
            _ => ("INTEGER", "TEXT"),
        };
        db.execute_unprepared(&format!(
            "CREATE TABLE import_list_managed_targets (
                import_list_id    {id_type} NOT NULL REFERENCES import_lists(id) ON DELETE CASCADE,
                version_target_id {id_type} NOT NULL REFERENCES version_targets(id) ON DELETE CASCADE,
                media_type        TEXT NOT NULL CHECK (media_type IN ('movie', 'series', 'anime')),
                tmdb_id           INTEGER NOT NULL,
                added_at          {ts_type} NOT NULL,
                PRIMARY KEY (import_list_id, version_target_id)
            );"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_import_list_managed_targets_target \
             ON import_list_managed_targets (version_target_id);",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 6. Drop provenance table.
        db.execute_unprepared("DROP TABLE IF EXISTS import_list_managed_targets;")
            .await?;

        // 5. import_lists.sync_level.
        db.execute_unprepared("ALTER TABLE import_lists DROP COLUMN sync_level;")
            .await?;

        // 4. download_clients.options_json.
        db.execute_unprepared("ALTER TABLE download_clients DROP COLUMN options_json;")
            .await?;

        // 3. quality_profiles.language.
        db.execute_unprepared("ALTER TABLE quality_profiles DROP COLUMN language;")
            .await?;

        // 2. quality_profile_items.preferred_mb_per_min.
        db.execute_unprepared("ALTER TABLE quality_profile_items DROP COLUMN preferred_mb_per_min;")
            .await?;

        // 1. quality_definitions: restore UNIQUE(quality_name) and keep only 'movie' rows.
        db.execute_unprepared("DROP INDEX IF EXISTS uq_quality_definitions_media_quality;")
            .await?;
        db.execute_unprepared("DELETE FROM quality_definitions WHERE media_type <> 'movie';")
            .await?;
        match backend {
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["quality_definitions"], || async move {
                    db.execute_unprepared(
                        "CREATE TABLE quality_definitions_old (
                            id                   INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                            quality_name         TEXT NOT NULL UNIQUE,
                            title                TEXT NOT NULL,
                            min_mb_per_min       DOUBLE PRECISION NOT NULL,
                            max_mb_per_min       DOUBLE PRECISION NULL,
                            preferred_mb_per_min DOUBLE PRECISION NULL,
                            CHECK (
                                min_mb_per_min >= 0
                                AND (max_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min)
                                AND (preferred_mb_per_min IS NULL OR preferred_mb_per_min >= 0)
                            )
                        );",
                    )
                    .await?;
                    db.execute_unprepared(
                        "INSERT INTO quality_definitions_old \
                         (id, quality_name, title, min_mb_per_min, max_mb_per_min, preferred_mb_per_min) \
                         SELECT id, quality_name, title, min_mb_per_min, max_mb_per_min, preferred_mb_per_min \
                         FROM quality_definitions;",
                    )
                    .await?;
                    db.execute_unprepared("DROP TABLE quality_definitions;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE quality_definitions_old RENAME TO quality_definitions;",
                    )
                    .await?;
                    Ok(())
                })
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE quality_definitions DROP COLUMN IF EXISTS media_type;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE quality_definitions \
                     ADD CONSTRAINT quality_definitions_quality_name_key UNIQUE (quality_name);",
                )
                .await?;
            }
            _ => {}
        }

        Ok(())
    }
}
