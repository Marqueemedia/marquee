//! Migration 0026: Multi-User Import Lists & Per-User Visibility Preferences.
//!
//! Adds ownership and sharing columns to `import_lists` and creates `user_import_list_preferences`
//! identically on SQLite and PostgreSQL:
//! - `import_lists.owner_user_id TEXT NULL REFERENCES users(id) ON DELETE CASCADE`
//!   (`NULL` = global admin list; `Some(user_id)` = personal user list)
//! - `import_lists.shared_with_users BOOLEAN NOT NULL DEFAULT FALSE`
//!   (privacy-safe default: existing and newly created global lists stay admin-only until shared)
//! - `user_import_list_preferences` stores per-user Show/Hide overrides for lists.
//!
//! `down()` drops `user_import_list_preferences`, removes personal lists (`owner_user_id IS NOT NULL`),
//! and drops the two columns (via `ALTER TABLE` on PostgreSQL and `rebuild_sqlite_import_lists` on SQLite).

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

use super::m20270101_000024_import_lists_expansion::rebuild_sqlite_import_lists;
use super::m20270101_000025_import_lists_oauth_providers::IMPORT_LIST_PROVIDER_CHECK_V4;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                db.execute_unprepared(
                    "ALTER TABLE import_lists ADD COLUMN owner_user_id TEXT NULL REFERENCES users(id) ON DELETE CASCADE;",
                )
                .await?;
                db.execute_unprepared(
                    "ALTER TABLE import_lists ADD COLUMN shared_with_users BOOLEAN NOT NULL DEFAULT FALSE;",
                )
                .await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE import_lists \
                     ADD COLUMN owner_user_id TEXT NULL REFERENCES users(id) ON DELETE CASCADE, \
                     ADD COLUMN shared_with_users BOOLEAN NOT NULL DEFAULT FALSE;",
                )
                .await?;
            }
            _ => {}
        }

        db.execute_unprepared(
            "CREATE INDEX idx_import_lists_owner_user_id ON import_lists (owner_user_id);",
        )
        .await?;
        db.execute_unprepared(
            "CREATE INDEX idx_import_lists_discover_visibility \
             ON import_lists (enabled, show_on_discover, owner_user_id, shared_with_users);",
        )
        .await?;

        let create_prefs = match manager.get_database_backend() {
            DbBackend::Postgres => {
                "CREATE TABLE user_import_list_preferences (
                    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    import_list_id  BIGINT NOT NULL REFERENCES import_lists(id) ON DELETE CASCADE,
                    hidden          BOOLEAN NOT NULL DEFAULT FALSE,
                    updated_at      TIMESTAMP WITH TIME ZONE NOT NULL,
                    PRIMARY KEY (user_id, import_list_id)
                );"
            }
            _ => {
                "CREATE TABLE user_import_list_preferences (
                    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    import_list_id  INTEGER NOT NULL REFERENCES import_lists(id) ON DELETE CASCADE,
                    hidden          BOOLEAN NOT NULL DEFAULT FALSE,
                    updated_at      TEXT NOT NULL,
                    PRIMARY KEY (user_id, import_list_id)
                );"
            }
        };
        db.execute_unprepared(create_prefs).await?;
        db.execute_unprepared(
            "CREATE INDEX idx_user_import_list_prefs_list \
             ON user_import_list_preferences (import_list_id);",
        )
        .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        db.execute_unprepared("DROP TABLE IF EXISTS user_import_list_preferences;")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS idx_import_lists_discover_visibility;")
            .await?;
        db.execute_unprepared("DROP INDEX IF EXISTS idx_import_lists_owner_user_id;")
            .await?;
        db.execute_unprepared(
            "DELETE FROM import_list_items \
             WHERE import_list_id IN (SELECT id FROM import_lists WHERE owner_user_id IS NOT NULL);",
        )
        .await?;
        db.execute_unprepared(
            "DELETE FROM import_list_tags \
             WHERE import_list_id IN (SELECT id FROM import_lists WHERE owner_user_id IS NOT NULL);",
        )
        .await?;
        db.execute_unprepared("DELETE FROM import_lists WHERE owner_user_id IS NOT NULL;")
            .await?;

        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_import_lists(manager, IMPORT_LIST_PROVIDER_CHECK_V4, None).await?;
            }
            DbBackend::Postgres => {
                db.execute_unprepared(
                    "ALTER TABLE import_lists \
                     DROP COLUMN owner_user_id, \
                     DROP COLUMN shared_with_users;",
                )
                .await?;
            }
            _ => {}
        }

        Ok(())
    }
}
