//! Migration 0032: Acquisition pipeline reliability & Arr v3 metadata parity.
//!
//! Dual SQLite + PostgreSQL schema changes:
//! - `pending_delayed_grabs`: add nullable `download_client_id` FK (`download_clients(id) ON DELETE SET NULL`)
//!   + `idx_pdg_download_client` so delayed grabs preserve pinned client routing.
//! - `media_items`: add nullable `original_title`.
//! - `movie_details`: add nullable `studio`, `popularity`, and `youtube_trailer_id`.
//! - `series_details`: add nullable `air_time`.
//! - `episodes`: add nullable `tvdb_id`.
//! - New join tables (87 -> 89 tables): `activity_history_episodes` and `download_blocklist_episodes`
//!   with `ON DELETE CASCADE` and episode lookup indexes.
//! - Recreate `uq_td_active_client_ext` excluding `'imported_seeding'` so re-grabs / second-version
//!   grabs can proceed while an earlier copy is still seeding.
//!
//! `down()` cleanly reverses every change on both SQLite and PostgreSQL (reusing
//! `rebuild_pending_delayed_grabs` on SQLite to drop the FK column with full index/CHECK parity).

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

use super::m20261220_000007_wave4_sqlite_check_parity::rebuild_pending_delayed_grabs;
use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();
        let id_type = match backend {
            DbBackend::Postgres => "BIGINT",
            _ => "INTEGER",
        };

        // 1. pending_delayed_grabs.download_client_id
        db.execute_unprepared(&format!(
            "ALTER TABLE pending_delayed_grabs \
             ADD COLUMN download_client_id {id_type} NULL \
             REFERENCES download_clients(id) ON DELETE SET NULL;"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_pdg_download_client \
             ON pending_delayed_grabs (download_client_id);",
        )
        .await?;

        // 2. media_items.original_title
        db.execute_unprepared("ALTER TABLE media_items ADD COLUMN original_title TEXT NULL;")
            .await?;

        // 3. movie_details.{studio, popularity, youtube_trailer_id}
        db.execute_unprepared("ALTER TABLE movie_details ADD COLUMN studio TEXT NULL;")
            .await?;
        db.execute_unprepared(
            "ALTER TABLE movie_details ADD COLUMN popularity DOUBLE PRECISION NULL;",
        )
        .await?;
        db.execute_unprepared("ALTER TABLE movie_details ADD COLUMN youtube_trailer_id TEXT NULL;")
            .await?;

        // 4. series_details.air_time
        db.execute_unprepared("ALTER TABLE series_details ADD COLUMN air_time TEXT NULL;")
            .await?;

        // 5. episodes.tvdb_id
        db.execute_unprepared(&format!(
            "ALTER TABLE episodes ADD COLUMN tvdb_id {id_type} NULL;"
        ))
        .await?;

        // 6. activity_history_episodes (87 -> 88 tables)
        db.execute_unprepared(&format!(
            "CREATE TABLE activity_history_episodes (
                activity_history_id {id_type} NOT NULL REFERENCES activity_history(id) ON DELETE CASCADE,
                episode_id          {id_type} NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                PRIMARY KEY (activity_history_id, episode_id)
            );"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_ahe_episode \
             ON activity_history_episodes (episode_id);",
        )
        .await?;

        // 7. download_blocklist_episodes (88 -> 89 tables)
        db.execute_unprepared(&format!(
            "CREATE TABLE download_blocklist_episodes (
                blocklist_id {id_type} NOT NULL REFERENCES download_blocklist(id) ON DELETE CASCADE,
                episode_id   {id_type} NOT NULL REFERENCES episodes(id) ON DELETE CASCADE,
                PRIMARY KEY (blocklist_id, episode_id)
            );"
        ))
        .await?;
        db.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_dbe_episode \
             ON download_blocklist_episodes (episode_id);",
        )
        .await?;

        // 8. Allow new active tracked downloads for the same (client_id, external_id) while an
        //    earlier copy is already in 'imported_seeding'.
        db.execute_unprepared("DROP INDEX IF EXISTS uq_td_active_client_ext;")
            .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_td_active_client_ext \
             ON tracked_downloads (client_id, external_id) \
             WHERE client_id IS NOT NULL AND external_id IS NOT NULL \
             AND state NOT IN ('imported_seeding', 'imported', 'failed', 'removed');",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();

        // 1. Normalize colliding 'imported_seeding' rows before restoring the stricter pre-m0032
        //    `uq_td_active_client_ext` unique index so rollback cannot fail or leave SQLite indexless.
        db.execute_unprepared(
            "UPDATE tracked_downloads \
             SET state = 'imported' \
             WHERE state = 'imported_seeding' \
               AND client_id IS NOT NULL \
               AND external_id IS NOT NULL \
               AND ( \
                 EXISTS ( \
                   SELECT 1 FROM tracked_downloads other \
                   WHERE other.id <> tracked_downloads.id \
                     AND other.client_id = tracked_downloads.client_id \
                     AND other.external_id = tracked_downloads.external_id \
                     AND other.state NOT IN ('imported_seeding', 'imported', 'failed', 'removed') \
                 ) \
                 OR id < ( \
                   SELECT MAX(other.id) FROM tracked_downloads other \
                   WHERE other.client_id = tracked_downloads.client_id \
                     AND other.external_id = tracked_downloads.external_id \
                     AND other.state = 'imported_seeding' \
                 ) \
               );",
        )
        .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS uq_td_active_client_ext;")
            .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_td_active_client_ext \
             ON tracked_downloads (client_id, external_id) \
             WHERE client_id IS NOT NULL AND external_id IS NOT NULL \
             AND state NOT IN ('imported', 'failed', 'removed');",
        )
        .await?;

        // 2. Drop new join tables.
        db.execute_unprepared("DROP TABLE IF EXISTS download_blocklist_episodes;")
            .await?;
        db.execute_unprepared("DROP TABLE IF EXISTS activity_history_episodes;")
            .await?;

        // 3. Drop idx_pdg_download_client before dropping column.
        db.execute_unprepared("DROP INDEX IF EXISTS idx_pdg_download_client;")
            .await?;

        // 4. Drop added columns identically across PostgreSQL and SQLite.
        match backend {
            DbBackend::Postgres => {
                db.execute_unprepared("ALTER TABLE episodes DROP COLUMN IF EXISTS tvdb_id;")
                    .await?;
                db.execute_unprepared("ALTER TABLE series_details DROP COLUMN IF EXISTS air_time;")
                    .await?;
                db.execute_unprepared(
                    "ALTER TABLE movie_details \
                     DROP COLUMN IF EXISTS youtube_trailer_id, \
                     DROP COLUMN IF EXISTS popularity, \
                     DROP COLUMN IF EXISTS studio;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE media_items DROP COLUMN IF EXISTS original_title;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE pending_delayed_grabs DROP COLUMN IF EXISTS download_client_id;",
                )
                .await?;
            }
            DbBackend::Sqlite => {
                db.execute_unprepared("ALTER TABLE episodes DROP COLUMN tvdb_id;")
                    .await?;
                db.execute_unprepared("ALTER TABLE series_details DROP COLUMN air_time;")
                    .await?;
                db.execute_unprepared("ALTER TABLE movie_details DROP COLUMN youtube_trailer_id;")
                    .await?;
                db.execute_unprepared("ALTER TABLE movie_details DROP COLUMN popularity;")
                    .await?;
                db.execute_unprepared("ALTER TABLE movie_details DROP COLUMN studio;")
                    .await?;
                db.execute_unprepared("ALTER TABLE media_items DROP COLUMN original_title;")
                    .await?;
                // Rebuild pending_delayed_grabs inside run_sqlite_table_rebuild so
                // PRAGMA foreign_keys = OFF prevents ON DELETE CASCADE from wiping
                // pending_delayed_grab_episodes when dropping the parent table.
                run_sqlite_table_rebuild(db, &["pending_delayed_grabs"], || async {
                    rebuild_pending_delayed_grabs(manager, true).await
                })
                .await?;
            }
            _ => {}
        }

        Ok(())
    }
}
