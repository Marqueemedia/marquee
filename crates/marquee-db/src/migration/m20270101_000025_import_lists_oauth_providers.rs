//! Migration 0025: Import Lists OAuth Providers (Simkl, AniList, MyAnimeList).
//!
//! Widens `import_lists.provider` CHECK constraint identically on SQLite (via
//! `run_sqlite_table_rebuild`, preserving every column, CHECK constraint, and foreign key)
//! and PostgreSQL (`ALTER TABLE`):
//! - `import_lists.provider`: `('mdblist', 'trakt', 'tmdb', 'plex', 'letterboxd', 'custom_json', 'custom_rss', 'simkl', 'anilist', 'myanimelist')`
//!
//! `down()` cleans up rows (and child `import_list_items` / `import_list_tags` rows) using
//! `'simkl'`, `'anilist'`, or `'myanimelist'` before narrowing the CHECK constraint back to V3.

use sea_orm_migration::{prelude::*, sea_orm::DbBackend};

use super::m20270101_000024_import_lists_expansion::{
    IMPORT_LIST_PROVIDER_CHECK_V3, cleanup_import_list_providers, rebuild_sqlite_import_lists,
    update_pg_import_list_provider_check,
};

#[derive(DeriveMigrationName)]
pub struct Migration;

pub(super) const IMPORT_LIST_PROVIDER_CHECK_V4: &str = "provider IN ('mdblist', 'trakt', 'tmdb', 'plex', 'letterboxd', 'custom_json', 'custom_rss', 'simkl', 'anilist', 'myanimelist')";
const OAUTH_PROVIDERS_IN: &str = "('simkl', 'anilist', 'myanimelist')";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_import_lists(manager, IMPORT_LIST_PROVIDER_CHECK_V4, None).await?;
            }
            DbBackend::Postgres => {
                update_pg_import_list_provider_check(manager, IMPORT_LIST_PROVIDER_CHECK_V4)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_import_lists(
                    manager,
                    IMPORT_LIST_PROVIDER_CHECK_V3,
                    Some(OAUTH_PROVIDERS_IN),
                )
                .await?;
            }
            DbBackend::Postgres => {
                cleanup_import_list_providers(manager.get_connection(), OAUTH_PROVIDERS_IN).await?;
                update_pg_import_list_provider_check(manager, IMPORT_LIST_PROVIDER_CHECK_V3)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
