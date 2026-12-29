use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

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
    Table,
    Id,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Libraries {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum RootFolders {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum LibraryRoutingRules {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum VersionTargets {
    Table,
    Id,
    MediaItemId,
    LibraryId,
    RootFolderId,
    Label,
    FolderPath,
    QualityProfileId,
    Monitored,
    MonitorPreset,
    Edition,
    MinimumAvailability,
    UseSeasonFolders,
    SourceKind,
    FileCount,
    TotalSizeBytes,
    MonitoredEpisodeCount,
    AvailableEpisodeCount,
    MissingMonitoredCount,
    BestResolution,
    BestHdr,
    CutoffMet,
    LastSearchedAt,
    RoutingMode,
    RoutedByRuleId,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum TrackedDownloads {
    Id,
    ClientId,
    ExternalId,
    Protocol,
    Category,
    ReleaseTitle,
    IndexerId,
    IndexerName,
    MediaItemId,
    VersionTargetId,
    Quality,
    CustomFormatScore,
    SizeBytes,
    State,
    StatusMessage,
    RetryCount,
    FallbackTriggered,
    FilesChecked,
    StalledSince,
    GrabbedAt,
    ImportedAt,
    UpdatedAt,
}

const PORTABLE_INDEX_STATEMENTS: &[&str] = &[
    // Hot-path scan & blocklist lookup indexes (H7)
    "CREATE INDEX IF NOT EXISTS idx_vt_root_folder_path ON version_targets (root_folder_id, folder_path);",
    "CREATE INDEX IF NOT EXISTS idx_blocklist_release_title ON download_blocklist (release_title);",
    "CREATE INDEX IF NOT EXISTS idx_blocklist_download_id ON download_blocklist (download_id) WHERE download_id IS NOT NULL;",
    // Concurrency-safe unique constraints (H8)
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_td_active_client_ext ON tracked_downloads (client_id, external_id) WHERE client_id IS NOT NULL AND external_id IS NOT NULL AND state NOT IN ('imported', 'failed', 'removed');",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_quality_profiles_source_ext ON quality_profiles (source, external_id) WHERE external_id IS NOT NULL;",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_custom_formats_source_ext ON custom_formats (source, external_id) WHERE external_id IS NOT NULL;",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_remote_path_mappings_host_remote ON remote_path_mappings (host, remote_path);",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_media_aliases_item_norm_src ON media_aliases (media_item_id, normalized_alias, source);",
    // High-churn partial-active & sorted indexes (M1)
    "CREATE INDEX IF NOT EXISTS idx_jobs_claim_queued ON jobs (queue_class, priority DESC, id ASC, run_after) WHERE state = 'queued';",
    "CREATE INDEX IF NOT EXISTS idx_outbox_pending_due ON outbox_events (next_attempt_at, id) WHERE state = 'pending';",
    "CREATE INDEX IF NOT EXISTS idx_outbox_processing_lease ON outbox_events (leased_until, id) WHERE state = 'processing';",
    "CREATE INDEX IF NOT EXISTS idx_td_active_id ON tracked_downloads (id) WHERE state NOT IN ('imported', 'failed', 'removed');",
    "CREATE INDEX IF NOT EXISTS idx_td_target_state ON tracked_downloads (version_target_id, state);",
    "CREATE INDEX IF NOT EXISTS idx_history_vt_created ON activity_history (version_target_id, created_at DESC, id DESC);",
];

const DROP_INDEX_NAMES: &[&str] = &[
    "idx_vt_root_folder_path",
    "idx_blocklist_release_title",
    "idx_blocklist_download_id",
    "uq_td_active_client_ext",
    "uq_quality_profiles_source_ext",
    "uq_custom_formats_source_ext",
    "uq_remote_path_mappings_host_remote",
    "uq_media_aliases_item_norm_src",
    "idx_jobs_claim_queued",
    "idx_outbox_pending_due",
    "idx_outbox_processing_lease",
    "idx_td_active_id",
    "idx_td_target_state",
    "idx_history_vt_created",
    "idx_audit_logs_event_pattern",
];

async fn dedup_and_normalize_pre_hardening<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
    // 1. Deduplicate active tracked_downloads sharing (client_id, external_id), keeping newest row.
    db.execute_unprepared(
        r#"
        UPDATE tracked_downloads
        SET state = 'removed',
            status_message = COALESCE(status_message, 'Deduplicated during schema hardening')
        WHERE client_id IS NOT NULL
          AND external_id IS NOT NULL
          AND state NOT IN ('imported', 'failed', 'removed')
          AND id NOT IN (
              SELECT MAX(id)
              FROM tracked_downloads
              WHERE client_id IS NOT NULL
                AND external_id IS NOT NULL
                AND state NOT IN ('imported', 'failed', 'removed')
              GROUP BY client_id, external_id
          );
        "#,
    )
    .await?;

    // 2. Deduplicate (source, external_id) on quality_profiles & custom_formats without deleting rows.
    db.execute_unprepared(
        r#"
        UPDATE quality_profiles
        SET external_id = NULL
        WHERE external_id IS NOT NULL
          AND id NOT IN (
              SELECT MAX(id)
              FROM quality_profiles
              WHERE external_id IS NOT NULL
              GROUP BY source, external_id
          );
        "#,
    )
    .await?;
    db.execute_unprepared(
        r#"
        UPDATE custom_formats
        SET external_id = NULL
        WHERE external_id IS NOT NULL
          AND id NOT IN (
              SELECT MAX(id)
              FROM custom_formats
              WHERE external_id IS NOT NULL
              GROUP BY source, external_id
          );
        "#,
    )
    .await?;

    // 3. Deduplicate remote_path_mappings (host, remote_path) & media_aliases (media_item_id, normalized_alias, source).
    db.execute_unprepared(
        r#"
        DELETE FROM remote_path_mappings
        WHERE id NOT IN (
            SELECT MAX(id)
            FROM remote_path_mappings
            GROUP BY host, remote_path
        );
        "#,
    )
    .await?;
    db.execute_unprepared(
        r#"
        DELETE FROM media_aliases
        WHERE id NOT IN (
            SELECT MAX(id)
            FROM media_aliases
            GROUP BY media_item_id, normalized_alias, source
        );
        "#,
    )
    .await?;

    // 4. Clamp any anomalous negative counters or invalid enum strings before adding CHECK constraints.
    db.execute_unprepared(
        r#"
        UPDATE tracked_downloads SET size_bytes = 0 WHERE size_bytes < 0;
        UPDATE tracked_downloads SET retry_count = 0 WHERE retry_count < 0;
        UPDATE version_targets
        SET monitor_preset = 'all'
        WHERE monitor_preset NOT IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none');
        UPDATE version_targets SET file_count = 0 WHERE file_count < 0;
        UPDATE version_targets SET total_size_bytes = 0 WHERE total_size_bytes < 0;
        UPDATE version_targets SET monitored_episode_count = 0 WHERE monitored_episode_count < 0;
        UPDATE version_targets SET available_episode_count = 0 WHERE available_episode_count < 0;
        UPDATE version_targets SET missing_monitored_count = 0 WHERE missing_monitored_count < 0;
        "#,
    )
    .await?;

    Ok(())
}

async fn rebuild_sqlite_version_targets(
    manager: &SchemaManager<'_>,
    fk_library_action: ForeignKeyAction,
    with_hardened_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("version_targets_new"))
        .col(pk_big_id(VersionTargets::Id))
        .col(ColumnDef::new(VersionTargets::MediaItemId).big_integer().not_null())
        .col(ColumnDef::new(VersionTargets::LibraryId).big_integer().not_null())
        .col(ColumnDef::new(VersionTargets::RootFolderId).big_integer().not_null())
        .col(ColumnDef::new(VersionTargets::Label).string_len(64).not_null())
        .col(ColumnDef::new(VersionTargets::FolderPath).string_len(512).not_null())
        .col(ColumnDef::new(VersionTargets::QualityProfileId).big_integer().null())
        .col(ColumnDef::new(VersionTargets::Monitored).boolean().not_null().default(true))
        .col(ColumnDef::new(VersionTargets::MonitorPreset).string_len(32).not_null().default("all"))
        .col(ColumnDef::new(VersionTargets::Edition).string_len(128).null())
        .col(ColumnDef::new(VersionTargets::MinimumAvailability).string_len(32).not_null().default("released"))
        .col(ColumnDef::new(VersionTargets::UseSeasonFolders).boolean().not_null().default(true))
        .col(ColumnDef::new(VersionTargets::SourceKind).string_len(32).not_null().default("manual"))
        .col(ColumnDef::new(VersionTargets::FileCount).integer().not_null().default(0))
        .col(ColumnDef::new(VersionTargets::TotalSizeBytes).big_integer().not_null().default(0))
        .col(ColumnDef::new(VersionTargets::MonitoredEpisodeCount).integer().not_null().default(0))
        .col(ColumnDef::new(VersionTargets::AvailableEpisodeCount).integer().not_null().default(0))
        .col(ColumnDef::new(VersionTargets::MissingMonitoredCount).integer().not_null().default(0))
        .col(ColumnDef::new(VersionTargets::BestResolution).string_len(32).null())
        .col(ColumnDef::new(VersionTargets::BestHdr).string_len(32).null())
        .col(ColumnDef::new(VersionTargets::CutoffMet).boolean().not_null().default(false))
        .col(col_ts_null(VersionTargets::LastSearchedAt))
        .col(col_ts(VersionTargets::CreatedAt))
        .col(col_ts(VersionTargets::UpdatedAt))
        .col(ColumnDef::new(VersionTargets::RoutingMode).string_len(16).not_null().default("auto"))
        .col(ColumnDef::new(VersionTargets::RoutedByRuleId).big_integer().null())
        .check(Expr::cust("minimum_availability IN ('announced', 'in_cinemas', 'released')"))
        .check(Expr::cust("source_kind IN ('manual', 'scan', 'collection', 'arr_api')"))
        .check(Expr::cust("routing_mode IN ('auto', 'pinned')"));

    if with_hardened_checks {
        create
            .check(Expr::cust(
                "monitor_preset IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none')",
            ))
            .check(Expr::cust(
                "file_count >= 0 AND total_size_bytes >= 0 AND monitored_episode_count >= 0 AND available_episode_count >= 0 AND missing_monitored_count >= 0",
            ));
    }

    create
        .foreign_key(
            ForeignKey::create()
                .name("fk_vt_media_item")
                .from(Alias::new("version_targets_new"), VersionTargets::MediaItemId)
                .to(MediaItems::Table, MediaItems::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_vt_library")
                .from(Alias::new("version_targets_new"), VersionTargets::LibraryId)
                .to(Libraries::Table, Libraries::Id)
                .on_delete(fk_library_action),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_vt_root_folder")
                .from(Alias::new("version_targets_new"), VersionTargets::RootFolderId)
                .to(RootFolders::Table, RootFolders::Id)
                .on_delete(ForeignKeyAction::Restrict),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_vt_quality_profile")
                .from(Alias::new("version_targets_new"), VersionTargets::QualityProfileId)
                .to(QualityProfiles::Table, QualityProfiles::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_vt_routed_by_rule")
                .from(Alias::new("version_targets_new"), VersionTargets::RoutedByRuleId)
                .to(LibraryRoutingRules::Table, LibraryRoutingRules::Id)
                .on_delete(ForeignKeyAction::SetNull),
        );

    manager.create_table(create.to_owned()).await?;

    db.execute_unprepared(
        r#"
        INSERT INTO version_targets_new (
            id, media_item_id, library_id, root_folder_id, label, folder_path,
            quality_profile_id, monitored, monitor_preset, edition, minimum_availability,
            use_season_folders, source_kind, file_count, total_size_bytes,
            monitored_episode_count, available_episode_count, missing_monitored_count,
            best_resolution, best_hdr, cutoff_met, last_searched_at,
            created_at, updated_at, routing_mode, routed_by_rule_id
        )
        SELECT
            id, media_item_id, library_id, root_folder_id, label, folder_path,
            quality_profile_id, monitored, monitor_preset, edition, minimum_availability,
            use_season_folders, source_kind, file_count, total_size_bytes,
            monitored_episode_count, available_episode_count, missing_monitored_count,
            best_resolution, best_hdr, cutoff_met, last_searched_at,
            created_at, updated_at, routing_mode, routed_by_rule_id
        FROM version_targets;
        "#,
    )
    .await?;

    db.execute_unprepared("DROP TABLE version_targets;").await?;
    db.execute_unprepared("ALTER TABLE version_targets_new RENAME TO version_targets;")
        .await?;

    for idx_sql in [
        "CREATE INDEX IF NOT EXISTS idx_vt_library_item ON version_targets (library_id, media_item_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_media_item ON version_targets (media_item_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_root_folder ON version_targets (root_folder_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_quality_profile ON version_targets (quality_profile_id);",
        "CREATE INDEX IF NOT EXISTS idx_vt_wanted_missing ON version_targets (monitored, missing_monitored_count);",
        "CREATE INDEX IF NOT EXISTS idx_vt_wanted_cutoff ON version_targets (monitored, cutoff_met, file_count);",
        "CREATE INDEX IF NOT EXISTS idx_vt_routed_by_rule ON version_targets (routed_by_rule_id);",
    ] {
        db.execute_unprepared(idx_sql).await?;
    }

    Ok(())
}

async fn rebuild_sqlite_tracked_downloads(
    manager: &SchemaManager<'_>,
    client_nullable: bool,
    with_hardened_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut client_col = ColumnDef::new(TrackedDownloads::ClientId);
    client_col.big_integer();
    if client_nullable {
        client_col.null();
    } else {
        client_col.not_null();
    }
    let client_fk_action = if client_nullable {
        ForeignKeyAction::SetNull
    } else {
        ForeignKeyAction::Restrict
    };

    let mut create = Table::create();
    create
        .table(Alias::new("tracked_downloads_new"))
        .col(pk_big_id(TrackedDownloads::Id))
        .col(client_col)
        .col(ColumnDef::new(TrackedDownloads::ExternalId).string_len(255).null())
        .col(ColumnDef::new(TrackedDownloads::Protocol).string_len(16).not_null())
        .col(ColumnDef::new(TrackedDownloads::Category).string_len(64).null())
        .col(ColumnDef::new(TrackedDownloads::ReleaseTitle).string_len(512).not_null())
        .col(ColumnDef::new(TrackedDownloads::IndexerId).big_integer().null())
        .col(ColumnDef::new(TrackedDownloads::IndexerName).string_len(128).null())
        .col(ColumnDef::new(TrackedDownloads::MediaItemId).big_integer().null())
        .col(ColumnDef::new(TrackedDownloads::VersionTargetId).big_integer().null())
        .col(ColumnDef::new(TrackedDownloads::Quality).string_len(64).null())
        .col(ColumnDef::new(TrackedDownloads::CustomFormatScore).integer().null())
        .col(ColumnDef::new(TrackedDownloads::SizeBytes).big_integer().null())
        .col(ColumnDef::new(TrackedDownloads::State).string_len(32).not_null())
        .col(ColumnDef::new(TrackedDownloads::StatusMessage).text().null())
        .col(ColumnDef::new(TrackedDownloads::RetryCount).integer().not_null().default(0))
        .col(ColumnDef::new(TrackedDownloads::FallbackTriggered).boolean().not_null().default(false))
        .col(ColumnDef::new(TrackedDownloads::FilesChecked).boolean().not_null().default(false))
        .col(col_ts_null(TrackedDownloads::StalledSince))
        .col(col_ts(TrackedDownloads::GrabbedAt))
        .col(col_ts_null(TrackedDownloads::ImportedAt))
        .col(col_ts(TrackedDownloads::UpdatedAt))
        .check(Expr::cust("protocol IN ('torrent', 'usenet')"))
        .check(Expr::cust(
            "state IN ('submitting', 'queued', 'downloading', 'relocating', 'importing', 'imported_seeding', 'imported', 'needs_manual_import', 'failed', 'removed')",
        ));

    if with_hardened_checks {
        create
            .check(Expr::cust("size_bytes IS NULL OR size_bytes >= 0"))
            .check(Expr::cust("retry_count >= 0"));
    }

    create
        .foreign_key(
            ForeignKey::create()
                .name("fk_td_client")
                .from(Alias::new("tracked_downloads_new"), TrackedDownloads::ClientId)
                .to(DownloadClients::Table, DownloadClients::Id)
                .on_delete(client_fk_action),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_td_indexer")
                .from(Alias::new("tracked_downloads_new"), TrackedDownloads::IndexerId)
                .to(Indexers::Table, Indexers::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_td_media_item")
                .from(Alias::new("tracked_downloads_new"), TrackedDownloads::MediaItemId)
                .to(MediaItems::Table, MediaItems::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_td_target")
                .from(Alias::new("tracked_downloads_new"), TrackedDownloads::VersionTargetId)
                .to(VersionTargets::Table, VersionTargets::Id)
                .on_delete(ForeignKeyAction::SetNull),
        );

    manager.create_table(create.to_owned()).await?;

    db.execute_unprepared(
        r#"
        INSERT INTO tracked_downloads_new (
            id, client_id, external_id, protocol, category, release_title,
            indexer_id, indexer_name, media_item_id, version_target_id, quality,
            custom_format_score, size_bytes, state, status_message, retry_count,
            fallback_triggered, files_checked, stalled_since, grabbed_at,
            imported_at, updated_at
        )
        SELECT
            id, client_id, external_id, protocol, category, release_title,
            indexer_id, indexer_name, media_item_id, version_target_id, quality,
            custom_format_score, size_bytes, state, status_message, retry_count,
            fallback_triggered, files_checked, stalled_since, grabbed_at,
            imported_at, updated_at
        FROM tracked_downloads;
        "#,
    )
    .await?;

    db.execute_unprepared("DROP TABLE tracked_downloads;").await?;
    db.execute_unprepared("ALTER TABLE tracked_downloads_new RENAME TO tracked_downloads;")
        .await?;

    for idx_sql in [
        "CREATE INDEX IF NOT EXISTS idx_td_state ON tracked_downloads (state);",
        "CREATE INDEX IF NOT EXISTS idx_td_client_ext ON tracked_downloads (client_id, external_id);",
        "CREATE INDEX IF NOT EXISTS idx_td_target ON tracked_downloads (version_target_id);",
        "CREATE INDEX IF NOT EXISTS idx_td_item ON tracked_downloads (media_item_id);",
        "CREATE INDEX IF NOT EXISTS idx_td_indexer ON tracked_downloads (indexer_id);",
    ] {
        db.execute_unprepared(idx_sql).await?;
    }

    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                dedup_and_normalize_pre_hardening(db).await?;

                // Normalize additional tables before adding Postgres CHECK constraints.
                db.execute_unprepared(
                    r#"
                    UPDATE libraries SET default_minimum_availability = 'released'
                    WHERE default_minimum_availability NOT IN ('announced', 'in_cinemas', 'released');
                    UPDATE libraries SET default_monitor_preset = 'all'
                    WHERE default_monitor_preset NOT IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none');
                    UPDATE download_blocklist SET protocol = 'torrent'
                    WHERE protocol NOT IN ('torrent', 'usenet');
                    UPDATE activity_history SET protocol = NULL
                    WHERE protocol IS NOT NULL AND protocol NOT IN ('torrent', 'usenet');
                    UPDATE profile_sync_sources SET media_type = 'movie'
                    WHERE media_type NOT IN ('movie', 'series', 'anime');
                    UPDATE media_files SET size_bytes = 0 WHERE size_bytes < 0;
                    UPDATE pending_delayed_grabs SET size_bytes = 0 WHERE size_bytes < 0;
                    UPDATE jobs SET attempts = 0 WHERE attempts < 0;
                    UPDATE jobs SET progress_current = 0 WHERE progress_current < 0;
                    UPDATE jobs SET progress_total = 0 WHERE progress_total < 0;
                    UPDATE outbox_events SET attempts = 0 WHERE attempts < 0;
                    UPDATE delay_profiles SET usenet_delay_mins = 0 WHERE usenet_delay_mins < 0;
                    UPDATE delay_profiles SET torrent_delay_mins = 0 WHERE torrent_delay_mins < 0;
                    UPDATE delay_profiles SET fallback_protocol_delay_mins = 0 WHERE fallback_protocol_delay_mins < 0;
                    UPDATE delay_profiles SET min_usenet_age_mins = 0 WHERE min_usenet_age_mins < 0;
                    UPDATE quality_definitions SET min_mb_per_min = 0 WHERE min_mb_per_min < 0;
                    UPDATE quality_definitions SET max_mb_per_min = min_mb_per_min WHERE max_mb_per_min IS NOT NULL AND max_mb_per_min < min_mb_per_min;
                    UPDATE quality_definitions SET preferred_mb_per_min = 0 WHERE preferred_mb_per_min IS NOT NULL AND preferred_mb_per_min < 0;
                    UPDATE quality_profile_items SET min_mb_per_min = 0 WHERE min_mb_per_min IS NOT NULL AND min_mb_per_min < 0;
                    UPDATE quality_profile_items SET max_mb_per_min = min_mb_per_min WHERE min_mb_per_min IS NOT NULL AND max_mb_per_min IS NOT NULL AND max_mb_per_min < min_mb_per_min;
                    UPDATE indexers SET rate_limit_per_min = 1 WHERE rate_limit_per_min <= 0;
                    UPDATE indexers SET minimum_seeders = 0 WHERE minimum_seeders < 0;
                    UPDATE indexers SET total_queries = 0 WHERE total_queries < 0;
                    UPDATE indexers SET total_failures = 0 WHERE total_failures < 0;
                    UPDATE indexers SET consecutive_failures = 0 WHERE consecutive_failures < 0;
                    UPDATE indexers SET avg_response_ms = 0 WHERE avg_response_ms < 0;
                    "#,
                )
                .await?;

                // H5: tracked_downloads.client_id nullable + ON DELETE SET NULL + CHECKs
                db.execute_unprepared(
                    r#"
                    ALTER TABLE tracked_downloads
                        ALTER COLUMN client_id DROP NOT NULL;
                    ALTER TABLE tracked_downloads
                        DROP CONSTRAINT IF EXISTS fk_td_client;
                    ALTER TABLE tracked_downloads
                        ADD CONSTRAINT fk_td_client
                        FOREIGN KEY (client_id) REFERENCES download_clients(id) ON DELETE SET NULL;
                    ALTER TABLE tracked_downloads
                        ADD CONSTRAINT chk_td_size_non_neg CHECK (size_bytes IS NULL OR size_bytes >= 0);
                    ALTER TABLE tracked_downloads
                        ADD CONSTRAINT chk_td_retry_non_neg CHECK (retry_count >= 0);
                    "#,
                )
                .await?;

                // H6: align fk_vt_library to ON DELETE RESTRICT (matching SQLite) + CHECKs
                db.execute_unprepared(
                    r#"
                    ALTER TABLE version_targets
                        DROP CONSTRAINT IF EXISTS fk_vt_library;
                    ALTER TABLE version_targets
                        ADD CONSTRAINT fk_vt_library
                        FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE RESTRICT;
                    ALTER TABLE version_targets
                        ADD CONSTRAINT chk_vt_monitor_preset
                        CHECK (monitor_preset IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none'));
                    ALTER TABLE version_targets
                        ADD CONSTRAINT chk_vt_rollups_non_neg
                        CHECK (
                            file_count >= 0
                            AND total_size_bytes >= 0
                            AND monitored_episode_count >= 0
                            AND available_episode_count >= 0
                            AND missing_monitored_count >= 0
                        );
                    "#,
                )
                .await?;

                // Additional enum & numeric CHECK constraints on PostgreSQL (M2, M3)
                db.execute_unprepared(
                    r#"
                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_default_min_avail
                        CHECK (default_minimum_availability IN ('announced', 'in_cinemas', 'released'));
                    ALTER TABLE libraries
                        ADD CONSTRAINT chk_libraries_default_monitor_preset
                        CHECK (default_monitor_preset IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none'));
                    ALTER TABLE download_blocklist
                        ADD CONSTRAINT chk_blocklist_protocol
                        CHECK (protocol IN ('torrent', 'usenet'));
                    ALTER TABLE activity_history
                        ADD CONSTRAINT chk_history_protocol
                        CHECK (protocol IS NULL OR protocol IN ('torrent', 'usenet'));
                    ALTER TABLE profile_sync_sources
                        ADD CONSTRAINT chk_profile_sync_media_type
                        CHECK (media_type IN ('movie', 'series', 'anime'));
                    ALTER TABLE media_files
                        ADD CONSTRAINT chk_media_files_size_non_neg
                        CHECK (size_bytes >= 0);
                    ALTER TABLE pending_delayed_grabs
                        ADD CONSTRAINT chk_pdg_size_non_neg
                        CHECK (size_bytes IS NULL OR size_bytes >= 0);
                    ALTER TABLE jobs
                        ADD CONSTRAINT chk_jobs_counters_non_neg
                        CHECK (attempts >= 0 AND progress_current >= 0 AND progress_total >= 0);
                    ALTER TABLE outbox_events
                        ADD CONSTRAINT chk_outbox_attempts_non_neg
                        CHECK (attempts >= 0);
                    ALTER TABLE delay_profiles
                        ADD CONSTRAINT chk_delay_profiles_non_neg
                        CHECK (
                            usenet_delay_mins >= 0
                            AND torrent_delay_mins >= 0
                            AND fallback_protocol_delay_mins >= 0
                            AND min_usenet_age_mins >= 0
                        );
                    ALTER TABLE quality_definitions
                        ADD CONSTRAINT chk_quality_defs_bitrate_non_neg
                        CHECK (
                            min_mb_per_min >= 0
                            AND (max_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min)
                            AND (preferred_mb_per_min IS NULL OR preferred_mb_per_min >= 0)
                        );
                    ALTER TABLE quality_profile_items
                        ADD CONSTRAINT chk_qp_items_bitrate_non_neg
                        CHECK (
                            (min_mb_per_min IS NULL OR min_mb_per_min >= 0)
                            AND (max_mb_per_min IS NULL OR min_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min)
                        );
                    ALTER TABLE indexers
                        ADD CONSTRAINT chk_indexers_counters_non_neg
                        CHECK (
                            rate_limit_per_min > 0
                            AND minimum_seeders >= 0
                            AND total_queries >= 0
                            AND total_failures >= 0
                            AND consecutive_failures >= 0
                            AND avg_response_ms >= 0
                        );
                    "#,
                )
                .await?;

                for idx_sql in PORTABLE_INDEX_STATEMENTS {
                    db.execute_unprepared(idx_sql).await?;
                }
                // Postgres-only prefix-LIKE index for `audit_logs.event_type` under non-C collation (L2)
                db.execute_unprepared(
                    "CREATE INDEX IF NOT EXISTS idx_audit_logs_event_pattern ON audit_logs (event_type varchar_pattern_ops, created_at DESC);",
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(
                    db,
                    &["version_targets", "tracked_downloads"],
                    || async {
                        dedup_and_normalize_pre_hardening(db).await?;
                        rebuild_sqlite_version_targets(manager, ForeignKeyAction::Restrict, true)
                            .await?;
                        rebuild_sqlite_tracked_downloads(manager, true, true).await?;
                        for idx_sql in PORTABLE_INDEX_STATEMENTS {
                            db.execute_unprepared(idx_sql).await?;
                        }
                        Ok(())
                    },
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                for idx_name in DROP_INDEX_NAMES {
                    db.execute_unprepared(&format!("DROP INDEX IF EXISTS {idx_name};"))
                        .await?;
                }
                db.execute_unprepared(
                    r#"
                    ALTER TABLE indexers DROP CONSTRAINT IF EXISTS chk_indexers_counters_non_neg;
                    ALTER TABLE quality_profile_items DROP CONSTRAINT IF EXISTS chk_qp_items_bitrate_non_neg;
                    ALTER TABLE quality_definitions DROP CONSTRAINT IF EXISTS chk_quality_defs_bitrate_non_neg;
                    ALTER TABLE delay_profiles DROP CONSTRAINT IF EXISTS chk_delay_profiles_non_neg;
                    ALTER TABLE outbox_events DROP CONSTRAINT IF EXISTS chk_outbox_attempts_non_neg;
                    ALTER TABLE jobs DROP CONSTRAINT IF EXISTS chk_jobs_counters_non_neg;
                    ALTER TABLE pending_delayed_grabs DROP CONSTRAINT IF EXISTS chk_pdg_size_non_neg;
                    ALTER TABLE media_files DROP CONSTRAINT IF EXISTS chk_media_files_size_non_neg;
                    ALTER TABLE profile_sync_sources DROP CONSTRAINT IF EXISTS chk_profile_sync_media_type;
                    ALTER TABLE activity_history DROP CONSTRAINT IF EXISTS chk_history_protocol;
                    ALTER TABLE download_blocklist DROP CONSTRAINT IF EXISTS chk_blocklist_protocol;
                    ALTER TABLE libraries DROP CONSTRAINT IF EXISTS chk_libraries_default_monitor_preset;
                    ALTER TABLE libraries DROP CONSTRAINT IF EXISTS chk_libraries_default_min_avail;

                    ALTER TABLE version_targets DROP CONSTRAINT IF EXISTS chk_vt_rollups_non_neg;
                    ALTER TABLE version_targets DROP CONSTRAINT IF EXISTS chk_vt_monitor_preset;
                    ALTER TABLE version_targets DROP CONSTRAINT IF EXISTS fk_vt_library;
                    ALTER TABLE version_targets
                        ADD CONSTRAINT fk_vt_library
                        FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE CASCADE;

                    ALTER TABLE tracked_downloads DROP CONSTRAINT IF EXISTS chk_td_retry_non_neg;
                    ALTER TABLE tracked_downloads DROP CONSTRAINT IF EXISTS chk_td_size_non_neg;
                    ALTER TABLE tracked_downloads DROP CONSTRAINT IF EXISTS fk_td_client;
                    DELETE FROM tracked_downloads WHERE client_id IS NULL;
                    ALTER TABLE tracked_downloads
                        ADD CONSTRAINT fk_td_client
                        FOREIGN KEY (client_id) REFERENCES download_clients(id) ON DELETE RESTRICT;
                    ALTER TABLE tracked_downloads
                        ALTER COLUMN client_id SET NOT NULL;
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(
                    db,
                    &["version_targets", "tracked_downloads"],
                    || async {
                        for idx_name in DROP_INDEX_NAMES {
                            db.execute_unprepared(&format!("DROP INDEX IF EXISTS {idx_name};"))
                                .await?;
                        }
                        // Clean up nullable client_id rows (and FK children while FK enforcement is OFF)
                        // before restoring `tracked_downloads.client_id NOT NULL`.
                        db.execute_unprepared(
                            "UPDATE activity_history SET tracked_download_id = NULL \
                             WHERE tracked_download_id IN (SELECT id FROM tracked_downloads WHERE client_id IS NULL);
                             DELETE FROM tracked_download_episodes \
                             WHERE tracked_download_id IN (SELECT id FROM tracked_downloads WHERE client_id IS NULL);
                             DELETE FROM active_download_claims \
                             WHERE tracked_download_id IN (SELECT id FROM tracked_downloads WHERE client_id IS NULL);
                             DELETE FROM tracked_downloads WHERE client_id IS NULL;",
                        )
                        .await?;
                        rebuild_sqlite_version_targets(manager, ForeignKeyAction::Cascade, false)
                            .await?;
                        rebuild_sqlite_tracked_downloads(manager, false, false).await?;
                        Ok(())
                    },
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
