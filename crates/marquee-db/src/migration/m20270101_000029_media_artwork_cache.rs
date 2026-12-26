//! Migration 0029: Local Media Artwork Cache (`media_artwork`).
//!
//! Dual SQLite + PostgreSQL schema addition (86 -> 87 tables):
//! - Adds `media_artwork` tracking cached local artwork files, SHA-256 hashes, dimensions,
//!   variant bitmasks, and retry backoff for `media_items`, `seasons`, and `collections`
//!   with mutually exclusive nullable FKs (`ON DELETE CASCADE`) and partial unique indexes.
//!
//! `down()` cleanly drops `media_artwork` on both SQLite and PostgreSQL.

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let backend = manager.get_database_backend();
        let (pk_type, id_type, ts_type) = match backend {
            DbBackend::Postgres => ("BIGSERIAL PRIMARY KEY", "BIGINT", "TIMESTAMPTZ"),
            _ => ("INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT", "INTEGER", "TEXT"),
        };

        db.execute_unprepared(&format!(
            "CREATE TABLE media_artwork (
                id              {pk_type},
                media_item_id   {id_type} NULL REFERENCES media_items(id) ON DELETE CASCADE,
                season_id       {id_type} NULL REFERENCES seasons(id) ON DELETE CASCADE,
                collection_id   {id_type} NULL REFERENCES collections(id) ON DELETE CASCADE,
                kind            TEXT NOT NULL
                    CHECK (kind IN ('poster', 'fanart', 'banner', 'clearlogo')),
                source_url      TEXT NOT NULL,
                source_url_hash TEXT NOT NULL,
                content_hash    TEXT NULL,
                format          TEXT NULL
                    CHECK (format IS NULL OR format IN ('jpeg', 'png', 'webp')),
                width           INTEGER NULL CHECK (width IS NULL OR width > 0),
                height          INTEGER NULL CHECK (height IS NULL OR height > 0),
                byte_size       {id_type} NOT NULL DEFAULT 0 CHECK (byte_size >= 0),
                variants_mask   INTEGER NOT NULL DEFAULT 0 CHECK (variants_mask >= 0),
                state           TEXT NOT NULL DEFAULT 'pending'
                    CHECK (state IN ('pending', 'cached', 'failed')),
                failure_count   INTEGER NOT NULL DEFAULT 0 CHECK (failure_count >= 0),
                last_error      TEXT NULL,
                next_retry_at   {ts_type} NULL,
                cached_at       {ts_type} NULL,
                updated_at      {ts_type} NOT NULL,
                CHECK (
                    (CASE WHEN media_item_id IS NOT NULL THEN 1 ELSE 0 END)
                  + (CASE WHEN season_id     IS NOT NULL THEN 1 ELSE 0 END)
                  + (CASE WHEN collection_id IS NOT NULL THEN 1 ELSE 0 END) = 1
                )
            );"
        ))
        .await?;

        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_media_artwork_media_kind \
             ON media_artwork (media_item_id, kind) WHERE media_item_id IS NOT NULL;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_media_artwork_season_kind \
             ON media_artwork (season_id, kind) WHERE season_id IS NOT NULL;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX uq_media_artwork_collection_kind \
             ON media_artwork (collection_id, kind) WHERE collection_id IS NOT NULL;",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_media_artwork_state_retry \
             ON media_artwork (state, next_retry_at);",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("DROP TABLE IF EXISTS media_artwork;")
            .await?;
        Ok(())
    }
}
