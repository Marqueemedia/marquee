//! Migration 0031: Add `'evicted'` state to `media_artwork.state` CHECK constraint.
//!
//! Soft-cap eviction (`enforce_soft_max_mb`) transitions old cached rows to `'evicted'` instead of
//! `'pending'` so scheduled `artwork_sync` runs do not immediately re-download evicted images in an
//! infinite thrashing loop. On-demand reads still re-hydrate `'evicted'` rows transparently.
//! SQLite uses `run_sqlite_table_rebuild` while preserving all 19 columns, all 3 `ON DELETE CASCADE`
//! FKs, all CHECK constraints, and all 4 indexes (`uq_media_artwork_{media,season,collection}_kind`
//! and `idx_media_artwork_state_retry`).

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const MEDIA_ARTWORK_COLUMNS: &str = "id, media_item_id, season_id, collection_id, kind, \
    source_url, source_url_hash, content_hash, format, width, height, byte_size, variants_mask, \
    state, failure_count, last_error, next_retry_at, cached_at, updated_at";

async fn rebuild_media_artwork_sqlite(
    manager: &SchemaManager<'_>,
    allow_evicted: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let state_check = if allow_evicted {
        "CHECK (state IN ('pending', 'cached', 'failed', 'evicted'))"
    } else {
        "CHECK (state IN ('pending', 'cached', 'failed'))"
    };
    run_sqlite_table_rebuild(db, &["media_artwork"], || async {
        if !allow_evicted {
            db.execute_unprepared(
                "UPDATE media_artwork SET state = 'pending' WHERE state = 'evicted';",
            )
            .await?;
        }
        db.execute_unprepared(&format!(
            "CREATE TABLE media_artwork_new (
                id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
                media_item_id   INTEGER NULL REFERENCES media_items(id) ON DELETE CASCADE,
                season_id       INTEGER NULL REFERENCES seasons(id) ON DELETE CASCADE,
                collection_id   INTEGER NULL REFERENCES collections(id) ON DELETE CASCADE,
                kind            TEXT NOT NULL
                    CHECK (kind IN ('poster', 'fanart', 'banner', 'clearlogo')),
                source_url      TEXT NOT NULL,
                source_url_hash TEXT NOT NULL,
                content_hash    TEXT NULL,
                format          TEXT NULL
                    CHECK (format IS NULL OR format IN ('jpeg', 'png', 'webp')),
                width           INTEGER NULL CHECK (width IS NULL OR width > 0),
                height          INTEGER NULL CHECK (height IS NULL OR height > 0),
                byte_size       INTEGER NOT NULL DEFAULT 0 CHECK (byte_size >= 0),
                variants_mask   INTEGER NOT NULL DEFAULT 0 CHECK (variants_mask >= 0),
                state           TEXT NOT NULL DEFAULT 'pending' {state_check},
                failure_count   INTEGER NOT NULL DEFAULT 0 CHECK (failure_count >= 0),
                last_error      TEXT NULL,
                next_retry_at   TEXT NULL,
                cached_at       TEXT NULL,
                updated_at      TEXT NOT NULL,
                CHECK (
                    (CASE WHEN media_item_id IS NOT NULL THEN 1 ELSE 0 END)
                  + (CASE WHEN season_id     IS NOT NULL THEN 1 ELSE 0 END)
                  + (CASE WHEN collection_id IS NOT NULL THEN 1 ELSE 0 END) = 1
                )
            );"
        ))
        .await?;
        db.execute_unprepared(&format!(
            "INSERT INTO media_artwork_new ({MEDIA_ARTWORK_COLUMNS}) \
             SELECT {MEDIA_ARTWORK_COLUMNS} FROM media_artwork;"
        ))
        .await?;
        db.execute_unprepared("DROP TABLE media_artwork;").await?;
        db.execute_unprepared("ALTER TABLE media_artwork_new RENAME TO media_artwork;")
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
    })
    .await
}

async fn replace_pg_state_check(db: &SchemaManagerConnection<'_>, allow_evicted: bool) -> Result<(), DbErr> {
    let check_sql = if allow_evicted {
        "CHECK (state IN ('pending', 'cached', 'failed', 'evicted'))"
    } else {
        "CHECK (state IN ('pending', 'cached', 'failed'))"
    };
    db.execute_unprepared(&format!(
        "DO $$
        DECLARE r RECORD;
        BEGIN
            FOR r IN
                SELECT conname
                FROM pg_constraint
                WHERE conrelid = 'media_artwork'::regclass
                  AND contype = 'c'
                  AND pg_get_constraintdef(oid) LIKE '%state%'
            LOOP
                EXECUTE format('ALTER TABLE media_artwork DROP CONSTRAINT %I', r.conname);
            END LOOP;
            ALTER TABLE media_artwork ADD CONSTRAINT chk_media_artwork_state {check_sql};
        END $$;"
    ))
    .await?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Postgres => replace_pg_state_check(manager.get_connection(), true).await,
            _ => rebuild_media_artwork_sqlite(manager, true).await,
        }
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                let db = manager.get_connection();
                db.execute_unprepared(
                    "UPDATE media_artwork SET state = 'pending' WHERE state = 'evicted';",
                )
                .await?;
                replace_pg_state_check(db, false).await
            }
            _ => rebuild_media_artwork_sqlite(manager, false).await,
        }
    }
}
