//! Migration 0024: Import Lists Expansion (TMDB, Plex, Letterboxd, Custom JSON, Custom RSS).
//!
//! Widens `import_lists.provider` CHECK constraint identically on SQLite (via
//! `run_sqlite_table_rebuild`, recreating every column, CHECK constraint, and foreign key)
//! and PostgreSQL (`ALTER TABLE`):
//! - `import_lists.provider`: `('mdblist', 'trakt', 'tmdb', 'plex', 'letterboxd', 'custom_json', 'custom_rss')`
//!
//! `down()` cleans up rows (and child `import_list_items` / `import_list_tags` rows) using any
//! of the 5 new providers before narrowing the CHECK constraint back so rollbacks never fail.

use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend, Statement},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const IMPORT_LIST_PROVIDER_CHECK_V2: &str = "provider IN ('mdblist', 'trakt')";
pub(super) const IMPORT_LIST_PROVIDER_CHECK_V3: &str =
    "provider IN ('mdblist', 'trakt', 'tmdb', 'plex', 'letterboxd', 'custom_json', 'custom_rss')";
const IMPORT_LIST_ACTION_CHECK: &str =
    "action IN ('browse_only', 'add_to_library', 'create_request')";
const IMPORT_LIST_MEDIA_FILTER_CHECK: &str = "media_filter IN ('all', 'movie', 'series', 'anime')";
const IMPORT_LIST_SYNC_STATUS_CHECK: &str =
    "last_sync_status IS NULL OR last_sync_status IN ('ok', 'partial', 'error')";

const EXPANDED_PROVIDERS_IN: &str = "('tmdb', 'plex', 'letterboxd', 'custom_json', 'custom_rss')";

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

pub(super) async fn cleanup_import_list_providers(
    db: &SchemaManagerConnection<'_>,
    providers_in_sql: &'static str,
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "DELETE FROM import_list_items
         WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider IN {providers_in_sql});"
    ))
    .await?;
    db.execute_unprepared(&format!(
        "DELETE FROM import_list_tags
         WHERE import_list_id IN (SELECT id FROM import_lists WHERE provider IN {providers_in_sql});"
    ))
    .await?;
    db.execute_unprepared(&format!(
        "DELETE FROM import_lists WHERE provider IN {providers_in_sql};"
    ))
    .await?;
    Ok(())
}

pub(super) async fn rebuild_sqlite_import_lists(
    manager: &SchemaManager<'_>,
    provider_check: &'static str,
    cleanup_providers_in: Option<&'static str>,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    run_sqlite_table_rebuild(
        db,
        &["import_lists", "import_list_items", "import_list_tags"],
        || async {
        if let Some(providers_in_sql) = cleanup_providers_in {
            cleanup_import_list_providers(db, providers_in_sql).await?;
        }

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
        Ok(())
    })
    .await
}

pub(super) async fn update_pg_import_list_provider_check(
    manager: &SchemaManager<'_>,
    provider_check: &'static str,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::Postgres,
            "SELECT conname FROM pg_constraint
             WHERE conrelid = 'import_lists'::regclass
               AND contype = 'c'
               AND pg_get_constraintdef(oid) LIKE '%provider%'",
        ))
        .await?;
    for row in rows {
        if let Ok(conname) = row.try_get_by_index::<String>(0) {
            db.execute_unprepared(&format!(
                r#"ALTER TABLE "import_lists" DROP CONSTRAINT IF EXISTS "{conname}";"#
            ))
            .await?;
        }
    }
    db.execute_unprepared(&format!(
        r#"ALTER TABLE "import_lists" ADD CONSTRAINT "chk_import_lists_provider" CHECK ({provider_check});"#
    ))
    .await?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        match manager.get_database_backend() {
            DbBackend::Sqlite => {
                rebuild_sqlite_import_lists(manager, IMPORT_LIST_PROVIDER_CHECK_V3, None).await?;
            }
            DbBackend::Postgres => {
                update_pg_import_list_provider_check(manager, IMPORT_LIST_PROVIDER_CHECK_V3)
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
                    IMPORT_LIST_PROVIDER_CHECK_V2,
                    Some(EXPANDED_PROVIDERS_IN),
                )
                .await?;
            }
            DbBackend::Postgres => {
                cleanup_import_list_providers(manager.get_connection(), EXPANDED_PROVIDERS_IN)
                    .await?;
                update_pg_import_list_provider_check(manager, IMPORT_LIST_PROVIDER_CHECK_V2)
                    .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
