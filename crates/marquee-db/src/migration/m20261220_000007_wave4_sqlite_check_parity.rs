use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
    sea_query::Expr,
};

use super::sqlite_rebuild::run_sqlite_table_rebuild;

#[derive(DeriveMigrationName)]
pub struct Migration;

const REBUILT_TABLES: &[&str] = &[
    "libraries",
    "download_blocklist",
    "activity_history",
    "profile_sync_sources",
    "media_files",
    "pending_delayed_grabs",
    "jobs",
    "outbox_events",
    "delay_profiles",
    "quality_definitions",
    "quality_profile_items",
    "indexers",
];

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

async fn normalize_legacy_sqlite_rows<C: ConnectionTrait>(db: &C) -> Result<(), DbErr> {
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
    Ok(())
}

async fn copy_drop_rename_and_index<C: ConnectionTrait>(
    db: &C,
    table: &str,
    new_table: &str,
    columns: &str,
    index_stmts: &[&str],
) -> Result<(), DbErr> {
    db.execute_unprepared(&format!(
        "INSERT INTO {new_table} ({columns}) SELECT {columns} FROM {table};"
    ))
    .await?;
    db.execute_unprepared(&format!("DROP TABLE {table};")).await?;
    db.execute_unprepared(&format!("ALTER TABLE {new_table} RENAME TO {table};"))
        .await?;
    for idx_sql in index_stmts {
        db.execute_unprepared(idx_sql).await?;
    }
    Ok(())
}

async fn rebuild_libraries(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("libraries_new"))
        .col(pk_big_id(Libraries::Id))
        .col(ColumnDef::new(Libraries::Name).string_len(128).not_null().unique_key())
        .col(ColumnDef::new(Libraries::MediaType).string_len(16).not_null())
        .col(ColumnDef::new(Libraries::DefaultQualityProfileId).big_integer().null())
        .col(ColumnDef::new(Libraries::ScanQualityProfileMode).string_len(32).not_null().default("none"))
        .col(ColumnDef::new(Libraries::ScanQualityProfileId).big_integer().null())
        .col(ColumnDef::new(Libraries::DefaultMonitorPreset).string_len(32).not_null().default("all"))
        .col(ColumnDef::new(Libraries::DefaultMinimumAvailability).string_len(32).not_null().default("released"))
        .col(ColumnDef::new(Libraries::DefaultUseSeasonFolders).boolean().not_null().default(true))
        .col(ColumnDef::new(Libraries::MonitorOnScan).boolean().not_null().default(false))
        .col(ColumnDef::new(Libraries::Enabled).boolean().not_null().default(true))
        .col(col_ts(Libraries::CreatedAt))
        .col(col_ts(Libraries::UpdatedAt))
        .check(Expr::cust("media_type IN ('movie', 'series', 'anime')"))
        .check(Expr::cust(
            "scan_quality_profile_mode IN ('none', 'library_default', 'explicit', 'best_match')",
        ));

    if with_parity_checks {
        create
            .check(Expr::cust(
                "default_minimum_availability IN ('announced', 'in_cinemas', 'released')",
            ))
            .check(Expr::cust(
                "default_monitor_preset IN ('all', 'future', 'missing', 'existing', 'first_season', 'latest_season', 'pilot', 'none')",
            ));
    }

    create
        .foreign_key(
            ForeignKey::create()
                .name("fk_libraries_default_qp")
                .from(Alias::new("libraries_new"), Libraries::DefaultQualityProfileId)
                .to(QualityProfiles::Table, QualityProfiles::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_libraries_scan_qp")
                .from(Alias::new("libraries_new"), Libraries::ScanQualityProfileId)
                .to(QualityProfiles::Table, QualityProfiles::Id)
                .on_delete(ForeignKeyAction::SetNull),
        );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "libraries",
        "libraries_new",
        "id, name, media_type, default_quality_profile_id, scan_quality_profile_mode, \
         scan_quality_profile_id, default_monitor_preset, default_minimum_availability, \
         default_use_season_folders, monitor_on_scan, enabled, created_at, updated_at",
        &[
            "CREATE INDEX IF NOT EXISTS idx_libraries_default_qp ON libraries (default_quality_profile_id);",
            "CREATE INDEX IF NOT EXISTS idx_libraries_scan_qp ON libraries (scan_quality_profile_id);",
        ],
    )
    .await
}

async fn rebuild_download_blocklist(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("download_blocklist_new"))
        .col(pk_big_id(DownloadBlocklist::Id))
        .col(ColumnDef::new(DownloadBlocklist::MediaItemId).big_integer().null())
        .col(ColumnDef::new(DownloadBlocklist::IndexerName).string_len(128).null())
        .col(ColumnDef::new(DownloadBlocklist::Protocol).string_len(16).not_null())
        .col(ColumnDef::new(DownloadBlocklist::ReleaseTitle).string_len(512).not_null())
        .col(ColumnDef::new(DownloadBlocklist::DownloadId).string_len(255).null())
        .col(ColumnDef::new(DownloadBlocklist::Reason).text().not_null())
        .col(col_ts(DownloadBlocklist::CreatedAt));

    if with_parity_checks {
        create.check(Expr::cust("protocol IN ('torrent', 'usenet')"));
    }

    create.foreign_key(
        ForeignKey::create()
            .name("fk_blocklist_media_item")
            .from(Alias::new("download_blocklist_new"), DownloadBlocklist::MediaItemId)
            .to(MediaItems::Table, MediaItems::Id)
            .on_delete(ForeignKeyAction::SetNull),
    );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "download_blocklist",
        "download_blocklist_new",
        "id, media_item_id, indexer_name, protocol, release_title, download_id, reason, created_at",
        &[
            "CREATE INDEX IF NOT EXISTS idx_blocklist_media_item ON download_blocklist (media_item_id);",
            "CREATE INDEX IF NOT EXISTS idx_blocklist_created ON download_blocklist (created_at);",
            "CREATE INDEX IF NOT EXISTS idx_blocklist_release_title ON download_blocklist (release_title);",
            "CREATE INDEX IF NOT EXISTS idx_blocklist_download_id ON download_blocklist (download_id) WHERE download_id IS NOT NULL;",
        ],
    )
    .await
}

async fn rebuild_activity_history(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("activity_history_new"))
        .col(pk_big_id(ActivityHistory::Id))
        .col(ColumnDef::new(ActivityHistory::EventType).string_len(32).not_null())
        .col(ColumnDef::new(ActivityHistory::MediaItemId).big_integer().null())
        .col(ColumnDef::new(ActivityHistory::VersionTargetId).big_integer().null())
        .col(ColumnDef::new(ActivityHistory::EpisodeId).big_integer().null())
        .col(ColumnDef::new(ActivityHistory::TrackedDownloadId).big_integer().null())
        .col(ColumnDef::new(ActivityHistory::SourceTitle).string_len(512).not_null())
        .col(ColumnDef::new(ActivityHistory::Quality).string_len(64).null())
        .col(ColumnDef::new(ActivityHistory::CustomFormatScore).integer().null())
        .col(ColumnDef::new(ActivityHistory::Protocol).string_len(16).null())
        .col(ColumnDef::new(ActivityHistory::IndexerName).string_len(128).null())
        .col(ColumnDef::new(ActivityHistory::DownloadClientName).string_len(128).null())
        .col(ColumnDef::new(ActivityHistory::DetailsJson).text().not_null().default("{}"))
        .col(col_ts(ActivityHistory::CreatedAt))
        .check(Expr::cust(
            "event_type IN ('grabbed', 'imported', 'upgraded', 'failed', 'blocklisted', 'import_failed', 'relocated', 'deleted')",
        ));

    if with_parity_checks {
        create.check(Expr::cust(
            "protocol IS NULL OR protocol IN ('torrent', 'usenet')",
        ));
    }

    create
        .foreign_key(
            ForeignKey::create()
                .name("fk_history_media_item")
                .from(Alias::new("activity_history_new"), ActivityHistory::MediaItemId)
                .to(MediaItems::Table, MediaItems::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_history_target")
                .from(Alias::new("activity_history_new"), ActivityHistory::VersionTargetId)
                .to(VersionTargets::Table, VersionTargets::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_history_episode")
                .from(Alias::new("activity_history_new"), ActivityHistory::EpisodeId)
                .to(Episodes::Table, Episodes::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_history_tracked")
                .from(Alias::new("activity_history_new"), ActivityHistory::TrackedDownloadId)
                .to(TrackedDownloads::Table, TrackedDownloads::Id)
                .on_delete(ForeignKeyAction::SetNull),
        );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "activity_history",
        "activity_history_new",
        "id, event_type, media_item_id, version_target_id, episode_id, tracked_download_id, \
         source_title, quality, custom_format_score, protocol, indexer_name, \
         download_client_name, details_json, created_at",
        &[
            "CREATE INDEX IF NOT EXISTS idx_history_created ON activity_history (created_at);",
            "CREATE INDEX IF NOT EXISTS idx_history_item_created ON activity_history (media_item_id, created_at);",
            "CREATE INDEX IF NOT EXISTS idx_history_event_created ON activity_history (event_type, created_at);",
            "CREATE INDEX IF NOT EXISTS idx_history_vt ON activity_history (version_target_id);",
            "CREATE INDEX IF NOT EXISTS idx_history_ep ON activity_history (episode_id);",
            "CREATE INDEX IF NOT EXISTS idx_history_td ON activity_history (tracked_download_id);",
            "CREATE INDEX IF NOT EXISTS idx_history_vt_created ON activity_history (version_target_id, created_at DESC, id DESC);",
        ],
    )
    .await
}

async fn rebuild_profile_sync_sources(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("profile_sync_sources_new"))
        .col(pk_big_id(ProfileSyncSources::Id))
        .col(ColumnDef::new(ProfileSyncSources::Name).string_len(128).not_null())
        .col(ColumnDef::new(ProfileSyncSources::Kind).string_len(32).not_null())
        .col(ColumnDef::new(ProfileSyncSources::RepoUrl).string_len(512).not_null())
        .col(ColumnDef::new(ProfileSyncSources::Branch).string_len(64).not_null())
        .col(ColumnDef::new(ProfileSyncSources::MediaType).string_len(16).not_null())
        .col(ColumnDef::new(ProfileSyncSources::Enabled).boolean().not_null().default(true))
        .col(col_ts_null(ProfileSyncSources::LastSyncedAt))
        .col(ColumnDef::new(ProfileSyncSources::LastStatus).string_len(32).null())
        .col(ColumnDef::new(ProfileSyncSources::LastError).text().null())
        .col(col_ts(ProfileSyncSources::CreatedAt))
        .col(col_ts(ProfileSyncSources::UpdatedAt))
        .col(ColumnDef::new(ProfileSyncSources::SelectedProfilesJson).text().null())
        .col(ColumnDef::new(ProfileSyncSources::LastEtag).text().null())
        .col(
            ColumnDef::new(ProfileSyncSources::SyncPolicy)
                .string_len(32)
                .not_null()
                .default("overwrite"),
        );

    if with_parity_checks {
        create.check(Expr::cust("media_type IN ('movie', 'series', 'anime')"));
    }

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "profile_sync_sources",
        "profile_sync_sources_new",
        "id, name, kind, repo_url, branch, media_type, enabled, last_synced_at, \
         last_status, last_error, created_at, updated_at, selected_profiles_json, \
         last_etag, sync_policy",
        &[],
    )
    .await
}

async fn rebuild_media_files(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("media_files_new"))
        .col(pk_big_id(MediaFiles::Id))
        .col(ColumnDef::new(MediaFiles::VersionTargetId).big_integer().not_null())
        .col(ColumnDef::new(MediaFiles::RelativePath).string_len(512).not_null())
        .col(ColumnDef::new(MediaFiles::SizeBytes).big_integer().not_null().default(0))
        .col(ColumnDef::new(MediaFiles::PartNumber).integer().null())
        .col(ColumnDef::new(MediaFiles::Resolution).string_len(32).null())
        .col(ColumnDef::new(MediaFiles::VideoCodec).string_len(32).null())
        .col(ColumnDef::new(MediaFiles::HdrFormat).string_len(32).null())
        .col(ColumnDef::new(MediaFiles::AudioCodec).string_len(32).null())
        .col(ColumnDef::new(MediaFiles::AudioChannels).string_len(16).null())
        .col(ColumnDef::new(MediaFiles::AudioLanguages).string_len(255).null())
        .col(ColumnDef::new(MediaFiles::SubtitleLanguages).string_len(255).null())
        .col(ColumnDef::new(MediaFiles::ReleaseGroup).string_len(64).null())
        .col(ColumnDef::new(MediaFiles::QualitySource).string_len(32).null())
        .col(ColumnDef::new(MediaFiles::QualityTier).string_len(64).null())
        .col(ColumnDef::new(MediaFiles::CustomFormatScore).integer().null())
        .col(ColumnDef::new(MediaFiles::Edition).string_len(128).null())
        .col(ColumnDef::new(MediaFiles::OriginalFilename).string_len(512).null())
        .col(ColumnDef::new(MediaFiles::MediaInfoJson).text().null())
        .col(col_ts(MediaFiles::DiscoveredAt));

    if with_parity_checks {
        create.check(Expr::cust("size_bytes >= 0"));
    }

    create.foreign_key(
        ForeignKey::create()
            .name("fk_media_files_target")
            .from(Alias::new("media_files_new"), MediaFiles::VersionTargetId)
            .to(VersionTargets::Table, VersionTargets::Id)
            .on_delete(ForeignKeyAction::Cascade),
    );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "media_files",
        "media_files_new",
        "id, version_target_id, relative_path, size_bytes, part_number, resolution, \
         video_codec, hdr_format, audio_codec, audio_channels, audio_languages, \
         subtitle_languages, release_group, quality_source, quality_tier, \
         custom_format_score, edition, original_filename, media_info_json, discovered_at",
        &[
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_media_files_target_path ON media_files (version_target_id, relative_path);",
        ],
    )
    .await
}

pub(super) async fn rebuild_pending_delayed_grabs(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("pending_delayed_grabs_new"))
        .col(pk_big_id(PendingDelayedGrabs::Id))
        .col(ColumnDef::new(PendingDelayedGrabs::DelayProfileId).big_integer().null())
        .col(ColumnDef::new(PendingDelayedGrabs::MediaItemId).big_integer().not_null())
        .col(ColumnDef::new(PendingDelayedGrabs::VersionTargetId).big_integer().not_null())
        .col(ColumnDef::new(PendingDelayedGrabs::IndexerId).big_integer().null())
        .col(ColumnDef::new(PendingDelayedGrabs::IndexerName).string_len(128).null())
        .col(ColumnDef::new(PendingDelayedGrabs::Protocol).string_len(16).not_null())
        .col(ColumnDef::new(PendingDelayedGrabs::ReleaseTitle).string_len(512).not_null())
        .col(ColumnDef::new(PendingDelayedGrabs::DownloadUrlEnc).text().not_null())
        .col(ColumnDef::new(PendingDelayedGrabs::InfoHash).string_len(128).null())
        .col(ColumnDef::new(PendingDelayedGrabs::Quality).string_len(64).null())
        .col(ColumnDef::new(PendingDelayedGrabs::CustomFormatScore).integer().null())
        .col(ColumnDef::new(PendingDelayedGrabs::SizeBytes).big_integer().null())
        .col(ColumnDef::new(PendingDelayedGrabs::Reason).text().not_null())
        .col(col_ts(PendingDelayedGrabs::PublishedAt))
        .col(col_ts(PendingDelayedGrabs::GrabAfterAt))
        .col(ColumnDef::new(PendingDelayedGrabs::State).string_len(16).not_null().default("pending"))
        .col(col_ts(PendingDelayedGrabs::CreatedAt))
        .col(col_ts(PendingDelayedGrabs::UpdatedAt))
        .col(ColumnDef::new(PendingDelayedGrabs::RetryCount).integer().not_null().default(0))
        .col(ColumnDef::new(PendingDelayedGrabs::FallbackTriggered).boolean().not_null().default(false))
        .check(Expr::cust("protocol IN ('torrent', 'usenet')"))
        .check(Expr::cust("state IN ('pending', 'grabbed', 'superseded', 'cancelled')"));

    if with_parity_checks {
        create.check(Expr::cust("size_bytes IS NULL OR size_bytes >= 0"));
    }

    create
        .foreign_key(
            ForeignKey::create()
                .name("fk_pdg_delay_profile")
                .from(Alias::new("pending_delayed_grabs_new"), PendingDelayedGrabs::DelayProfileId)
                .to(DelayProfiles::Table, DelayProfiles::Id)
                .on_delete(ForeignKeyAction::SetNull),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_pdg_media_item")
                .from(Alias::new("pending_delayed_grabs_new"), PendingDelayedGrabs::MediaItemId)
                .to(MediaItems::Table, MediaItems::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_pdg_target")
                .from(Alias::new("pending_delayed_grabs_new"), PendingDelayedGrabs::VersionTargetId)
                .to(VersionTargets::Table, VersionTargets::Id)
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .name("fk_pdg_indexer")
                .from(Alias::new("pending_delayed_grabs_new"), PendingDelayedGrabs::IndexerId)
                .to(Indexers::Table, Indexers::Id)
                .on_delete(ForeignKeyAction::SetNull),
        );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "pending_delayed_grabs",
        "pending_delayed_grabs_new",
        "id, delay_profile_id, media_item_id, version_target_id, indexer_id, indexer_name, \
         protocol, release_title, download_url_enc, info_hash, quality, custom_format_score, \
         size_bytes, reason, published_at, grab_after_at, state, created_at, updated_at, \
         retry_count, fallback_triggered",
        &[
            "CREATE INDEX IF NOT EXISTS idx_pdg_state_grab_after ON pending_delayed_grabs (state, grab_after_at);",
            "CREATE INDEX IF NOT EXISTS idx_pdg_target ON pending_delayed_grabs (version_target_id);",
            "CREATE INDEX IF NOT EXISTS idx_pdg_media_item ON pending_delayed_grabs (media_item_id);",
            "CREATE INDEX IF NOT EXISTS idx_pdg_delay_profile ON pending_delayed_grabs (delay_profile_id);",
            "CREATE INDEX IF NOT EXISTS idx_pdg_indexer ON pending_delayed_grabs (indexer_id);",
        ],
    )
    .await
}

async fn rebuild_jobs(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("jobs_new"))
        .col(pk_big_id(Jobs::Id))
        .col(ColumnDef::new(Jobs::Kind).string_len(64).not_null())
        .col(ColumnDef::new(Jobs::QueueClass).string_len(16).not_null())
        .col(ColumnDef::new(Jobs::DedupKey).string_len(128).null())
        .col(ColumnDef::new(Jobs::Priority).integer().not_null().default(0))
        .col(ColumnDef::new(Jobs::PayloadJson).text().not_null().default("{}"))
        .col(ColumnDef::new(Jobs::State).string_len(16).not_null())
        .col(ColumnDef::new(Jobs::ProgressCurrent).integer().not_null().default(0))
        .col(ColumnDef::new(Jobs::ProgressTotal).integer().not_null().default(0))
        .col(ColumnDef::new(Jobs::ProgressMessage).text().null())
        .col(ColumnDef::new(Jobs::ResultJson).text().null())
        .col(ColumnDef::new(Jobs::ErrorMessage).text().null())
        .col(ColumnDef::new(Jobs::Attempts).integer().not_null().default(0))
        .col(ColumnDef::new(Jobs::MaxAttempts).integer().not_null().default(1))
        .col(col_ts(Jobs::RunAfter))
        .col(col_ts_null(Jobs::LeasedUntil))
        .col(ColumnDef::new(Jobs::CreatedByUserId).char_len(36).null())
        .col(col_ts(Jobs::CreatedAt))
        .col(col_ts_null(Jobs::StartedAt))
        .col(col_ts_null(Jobs::FinishedAt))
        .check(Expr::cust("queue_class IN ('disk_io', 'external_api', 'fast')"))
        .check(Expr::cust("state IN ('queued', 'running', 'succeeded', 'failed', 'cancelled')"))
        .check(Expr::cust("max_attempts >= 1"));

    if with_parity_checks {
        create.check(Expr::cust(
            "attempts >= 0 AND progress_current >= 0 AND progress_total >= 0",
        ));
    }

    create.foreign_key(
        ForeignKey::create()
            .name("fk_jobs_created_by_user")
            .from(Alias::new("jobs_new"), Jobs::CreatedByUserId)
            .to(Users::Table, Users::Id)
            .on_delete(ForeignKeyAction::SetNull),
    );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "jobs",
        "jobs_new",
        "id, kind, queue_class, dedup_key, priority, payload_json, state, \
         progress_current, progress_total, progress_message, result_json, error_message, \
         attempts, max_attempts, run_after, leased_until, created_by_user_id, \
         created_at, started_at, finished_at",
        &[
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_jobs_active_dedup ON jobs (dedup_key) WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running');",
            "CREATE INDEX IF NOT EXISTS idx_jobs_claim ON jobs (state, queue_class, priority, run_after);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_created_at ON jobs (created_at);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_lease ON jobs (state, leased_until);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_kind_created ON jobs (kind, created_at);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_state_created ON jobs (state, created_at);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_created_by ON jobs (created_by_user_id);",
            "CREATE INDEX IF NOT EXISTS idx_jobs_claim_queued ON jobs (queue_class, priority DESC, id ASC, run_after) WHERE state = 'queued';",
        ],
    )
    .await
}

async fn rebuild_outbox_events(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("outbox_events_new"))
        .col(pk_big_id(OutboxEvents::Id))
        .col(ColumnDef::new(OutboxEvents::Topic).string_len(64).not_null())
        .col(ColumnDef::new(OutboxEvents::DedupKey).string_len(255).null())
        .col(ColumnDef::new(OutboxEvents::PayloadJson).text().not_null())
        .col(ColumnDef::new(OutboxEvents::State).string_len(16).not_null().default("pending"))
        .col(ColumnDef::new(OutboxEvents::Attempts).integer().not_null().default(0))
        .col(col_ts(OutboxEvents::NextAttemptAt))
        .col(col_ts_null(OutboxEvents::LeasedUntil))
        .col(ColumnDef::new(OutboxEvents::LastError).text().null())
        .col(col_ts(OutboxEvents::CreatedAt))
        .check(Expr::cust("state IN ('pending', 'processing', 'sent', 'dead')"));

    if with_parity_checks {
        create.check(Expr::cust("attempts >= 0"));
    }

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "outbox_events",
        "outbox_events_new",
        "id, topic, dedup_key, payload_json, state, attempts, next_attempt_at, \
         leased_until, last_error, created_at",
        &[
            "CREATE INDEX IF NOT EXISTS idx_outbox_state_next ON outbox_events (state, next_attempt_at);",
            "CREATE INDEX IF NOT EXISTS idx_outbox_lease ON outbox_events (state, leased_until);",
            "CREATE INDEX IF NOT EXISTS idx_outbox_dedup_state ON outbox_events (dedup_key, state);",
            "CREATE INDEX IF NOT EXISTS idx_outbox_pending_due ON outbox_events (next_attempt_at, id) WHERE state = 'pending';",
            "CREATE INDEX IF NOT EXISTS idx_outbox_processing_lease ON outbox_events (leased_until, id) WHERE state = 'processing';",
        ],
    )
    .await
}

async fn rebuild_delay_profiles(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("delay_profiles_new"))
        .col(pk_big_id(DelayProfiles::Id))
        .col(ColumnDef::new(DelayProfiles::Name).string_len(128).not_null())
        .col(ColumnDef::new(DelayProfiles::Priority).integer().not_null().default(50))
        .col(ColumnDef::new(DelayProfiles::Enabled).boolean().not_null().default(true))
        .col(ColumnDef::new(DelayProfiles::IsDefault).boolean().not_null().default(false))
        .col(ColumnDef::new(DelayProfiles::PreferredProtocol).string_len(16).not_null().default("usenet"))
        .col(ColumnDef::new(DelayProfiles::UsenetDelayMins).integer().not_null().default(0))
        .col(ColumnDef::new(DelayProfiles::TorrentDelayMins).integer().not_null().default(0))
        .col(ColumnDef::new(DelayProfiles::FallbackProtocolDelayMins).integer().not_null().default(0))
        .col(ColumnDef::new(DelayProfiles::MinUsenetAgeMins).integer().not_null().default(0))
        .col(ColumnDef::new(DelayProfiles::BypassIfHighestQuality).boolean().not_null().default(false))
        .col(ColumnDef::new(DelayProfiles::BypassIfAboveCfScore).integer().null())
        .col(col_ts(DelayProfiles::CreatedAt))
        .col(col_ts(DelayProfiles::UpdatedAt))
        .check(Expr::cust("preferred_protocol IN ('usenet', 'torrent', 'none')"));

    if with_parity_checks {
        create.check(Expr::cust(
            "usenet_delay_mins >= 0 AND torrent_delay_mins >= 0 AND fallback_protocol_delay_mins >= 0 AND min_usenet_age_mins >= 0",
        ));
    }

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "delay_profiles",
        "delay_profiles_new",
        "id, name, priority, enabled, is_default, preferred_protocol, usenet_delay_mins, \
         torrent_delay_mins, fallback_protocol_delay_mins, min_usenet_age_mins, \
         bypass_if_highest_quality, bypass_if_above_cf_score, created_at, updated_at",
        &[
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_delay_profiles_single_default ON delay_profiles (is_default) WHERE is_default = TRUE;",
        ],
    )
    .await
}

async fn rebuild_quality_definitions(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("quality_definitions_new"))
        .col(pk_big_id(QualityDefinitions::Id))
        .col(ColumnDef::new(QualityDefinitions::QualityName).string_len(64).not_null().unique_key())
        .col(ColumnDef::new(QualityDefinitions::Title).string_len(64).not_null())
        .col(ColumnDef::new(QualityDefinitions::MinMbPerMin).double().not_null())
        .col(ColumnDef::new(QualityDefinitions::MaxMbPerMin).double().null())
        .col(ColumnDef::new(QualityDefinitions::PreferredMbPerMin).double().null());

    if with_parity_checks {
        create.check(Expr::cust(
            "min_mb_per_min >= 0 AND (max_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min) AND (preferred_mb_per_min IS NULL OR preferred_mb_per_min >= 0)",
        ));
    }

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "quality_definitions",
        "quality_definitions_new",
        "id, quality_name, title, min_mb_per_min, max_mb_per_min, preferred_mb_per_min",
        &[],
    )
    .await
}

async fn rebuild_quality_profile_items(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("quality_profile_items_new"))
        .col(pk_big_id(QualityProfileItems::Id))
        .col(ColumnDef::new(QualityProfileItems::QualityProfileId).big_integer().not_null())
        .col(ColumnDef::new(QualityProfileItems::Position).integer().not_null())
        .col(ColumnDef::new(QualityProfileItems::QualityName).string_len(64).not_null())
        .col(ColumnDef::new(QualityProfileItems::GroupName).string_len(64).null())
        .col(ColumnDef::new(QualityProfileItems::Allowed).boolean().not_null().default(true))
        .col(ColumnDef::new(QualityProfileItems::MinMbPerMin).double().null())
        .col(ColumnDef::new(QualityProfileItems::MaxMbPerMin).double().null());

    if with_parity_checks {
        create.check(Expr::cust(
            "(min_mb_per_min IS NULL OR min_mb_per_min >= 0) AND (max_mb_per_min IS NULL OR min_mb_per_min IS NULL OR max_mb_per_min >= min_mb_per_min)",
        ));
    }

    create.foreign_key(
        ForeignKey::create()
            .name("fk_qp_items_profile")
            .from(Alias::new("quality_profile_items_new"), QualityProfileItems::QualityProfileId)
            .to(QualityProfiles::Table, QualityProfiles::Id)
            .on_delete(ForeignKeyAction::Cascade),
    );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "quality_profile_items",
        "quality_profile_items_new",
        "id, quality_profile_id, position, quality_name, group_name, allowed, min_mb_per_min, max_mb_per_min",
        &[
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_qp_items_profile_quality ON quality_profile_items (quality_profile_id, quality_name);",
            "CREATE INDEX IF NOT EXISTS idx_qp_items_profile_pos ON quality_profile_items (quality_profile_id, position);",
        ],
    )
    .await
}

async fn rebuild_indexers(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    let db = manager.get_connection();
    let mut create = Table::create();
    create
        .table(Alias::new("indexers_new"))
        .col(pk_big_id(Indexers::Id))
        .col(ColumnDef::new(Indexers::Name).string_len(128).not_null().unique_key())
        .col(ColumnDef::new(Indexers::Protocol).string_len(16).not_null())
        .col(ColumnDef::new(Indexers::BaseUrl).string_len(512).not_null())
        .col(ColumnDef::new(Indexers::ApiKeyEnc).text().null())
        .col(ColumnDef::new(Indexers::CategoriesJson).text().not_null().default("[]"))
        .col(ColumnDef::new(Indexers::Enabled).boolean().not_null().default(true))
        .col(ColumnDef::new(Indexers::EnableRss).boolean().not_null().default(true))
        .col(ColumnDef::new(Indexers::EnableInteractiveSearch).boolean().not_null().default(true))
        .col(ColumnDef::new(Indexers::EnableAutomaticSearch).boolean().not_null().default(true))
        .col(ColumnDef::new(Indexers::Priority).integer().not_null().default(25))
        .col(ColumnDef::new(Indexers::RateLimitPerMin).integer().not_null().default(60))
        .col(ColumnDef::new(Indexers::MinimumSeeders).integer().not_null().default(0))
        .col(ColumnDef::new(Indexers::UseProxy).boolean().not_null().default(false))
        .col(ColumnDef::new(Indexers::DownloadClientId).big_integer().null())
        .col(ColumnDef::new(Indexers::ApiPath).string_len(128).not_null().default("/api"))
        .col(ColumnDef::new(Indexers::AdditionalParams).text().null())
        .col(ColumnDef::new(Indexers::RetentionDays).integer().null())
        .col(ColumnDef::new(Indexers::AllowInsecureTls).boolean().not_null().default(false))
        .col(ColumnDef::new(Indexers::TotalQueries).big_integer().not_null().default(0))
        .col(ColumnDef::new(Indexers::TotalFailures).big_integer().not_null().default(0))
        .col(ColumnDef::new(Indexers::ConsecutiveFailures).integer().not_null().default(0))
        .col(ColumnDef::new(Indexers::AvgResponseMs).integer().not_null().default(0))
        .col(ColumnDef::new(Indexers::LastError).text().null())
        .col(col_ts_null(Indexers::BackoffUntil))
        .col(col_ts_null(Indexers::LastCheckedAt))
        .col(ColumnDef::new(Indexers::SeedRatioLimit).double().null())
        .col(ColumnDef::new(Indexers::SeedTimeLimitMins).integer().null())
        .col(ColumnDef::new(Indexers::SeasonPackSeedTimeMins).integer().null())
        .col(ColumnDef::new(Indexers::FreeleechMode).string_len(16).not_null().default("none"))
        .col(ColumnDef::new(Indexers::SkipStalledStrikes).boolean().not_null().default(false))
        .col(ColumnDef::new(Indexers::LastRssGuid).text().null())
        .col(col_ts_null(Indexers::LastRssPubDate))
        .col(col_ts(Indexers::CreatedAt))
        .col(col_ts(Indexers::UpdatedAt))
        .check(Expr::cust("protocol IN ('newznab', 'torznab', 'torrent_rss')"))
        .check(Expr::cust("freeleech_mode IN ('none', 'prefer', 'only')"));

    if with_parity_checks {
        create.check(Expr::cust(
            "rate_limit_per_min > 0 AND minimum_seeders >= 0 AND total_queries >= 0 AND total_failures >= 0 AND consecutive_failures >= 0 AND avg_response_ms >= 0",
        ));
    }

    create.foreign_key(
        ForeignKey::create()
            .name("fk_indexers_download_client")
            .from(Alias::new("indexers_new"), Indexers::DownloadClientId)
            .to(DownloadClients::Table, DownloadClients::Id)
            .on_delete(ForeignKeyAction::SetNull),
    );

    manager.create_table(create.to_owned()).await?;
    copy_drop_rename_and_index(
        db,
        "indexers",
        "indexers_new",
        "id, name, protocol, base_url, api_key_enc, categories_json, enabled, enable_rss, \
         enable_interactive_search, enable_automatic_search, priority, rate_limit_per_min, \
         minimum_seeders, use_proxy, download_client_id, api_path, additional_params, \
         retention_days, allow_insecure_tls, total_queries, total_failures, \
         consecutive_failures, avg_response_ms, last_error, backoff_until, last_checked_at, \
         seed_ratio_limit, seed_time_limit_mins, season_pack_seed_time_mins, freeleech_mode, \
         skip_stalled_strikes, last_rss_guid, last_rss_pub_date, created_at, updated_at",
        &[
            "CREATE INDEX IF NOT EXISTS idx_indexers_dc ON indexers (download_client_id);",
        ],
    )
    .await
}

async fn rebuild_all_sqlite_tables(
    manager: &SchemaManager<'_>,
    with_parity_checks: bool,
) -> Result<(), DbErr> {
    rebuild_libraries(manager, with_parity_checks).await?;
    rebuild_download_blocklist(manager, with_parity_checks).await?;
    rebuild_activity_history(manager, with_parity_checks).await?;
    rebuild_profile_sync_sources(manager, with_parity_checks).await?;
    rebuild_media_files(manager, with_parity_checks).await?;
    rebuild_pending_delayed_grabs(manager, with_parity_checks).await?;
    rebuild_jobs(manager, with_parity_checks).await?;
    rebuild_outbox_events(manager, with_parity_checks).await?;
    rebuild_delay_profiles(manager, with_parity_checks).await?;
    rebuild_quality_definitions(manager, with_parity_checks).await?;
    rebuild_quality_profile_items(manager, with_parity_checks).await?;
    rebuild_indexers(manager, with_parity_checks).await?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // PostgreSQL already enforces all 13 CHECK constraints from migration 000004.
        if manager.get_database_backend() != DbBackend::Sqlite {
            return Ok(());
        }

        let db = manager.get_connection();
        run_sqlite_table_rebuild(db, REBUILT_TABLES, || async {
            normalize_legacy_sqlite_rows(db).await?;
            rebuild_all_sqlite_tables(manager, true).await
        })
        .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() != DbBackend::Sqlite {
            return Ok(());
        }

        let db = manager.get_connection();
        run_sqlite_table_rebuild(db, REBUILT_TABLES, || async {
            rebuild_all_sqlite_tables(manager, false).await
        })
        .await
    }
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum VersionTargets {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Episodes {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum TrackedDownloads {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum DownloadClients {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Libraries {
    Id,
    Name,
    MediaType,
    DefaultQualityProfileId,
    ScanQualityProfileMode,
    ScanQualityProfileId,
    DefaultMonitorPreset,
    DefaultMinimumAvailability,
    DefaultUseSeasonFolders,
    MonitorOnScan,
    Enabled,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum DownloadBlocklist {
    Id,
    MediaItemId,
    IndexerName,
    Protocol,
    ReleaseTitle,
    DownloadId,
    Reason,
    CreatedAt,
}

#[derive(DeriveIden)]
enum ActivityHistory {
    Id,
    EventType,
    MediaItemId,
    VersionTargetId,
    EpisodeId,
    TrackedDownloadId,
    SourceTitle,
    Quality,
    CustomFormatScore,
    Protocol,
    IndexerName,
    DownloadClientName,
    DetailsJson,
    CreatedAt,
}

#[derive(DeriveIden)]
enum ProfileSyncSources {
    Id,
    Name,
    Kind,
    RepoUrl,
    Branch,
    MediaType,
    Enabled,
    LastSyncedAt,
    LastStatus,
    LastError,
    CreatedAt,
    UpdatedAt,
    SelectedProfilesJson,
    LastEtag,
    SyncPolicy,
}

#[derive(DeriveIden)]
enum MediaFiles {
    Id,
    VersionTargetId,
    RelativePath,
    SizeBytes,
    PartNumber,
    Resolution,
    VideoCodec,
    HdrFormat,
    AudioCodec,
    AudioChannels,
    AudioLanguages,
    SubtitleLanguages,
    ReleaseGroup,
    QualitySource,
    QualityTier,
    CustomFormatScore,
    Edition,
    OriginalFilename,
    MediaInfoJson,
    DiscoveredAt,
}

#[derive(DeriveIden)]
enum PendingDelayedGrabs {
    Id,
    DelayProfileId,
    MediaItemId,
    VersionTargetId,
    IndexerId,
    IndexerName,
    Protocol,
    ReleaseTitle,
    DownloadUrlEnc,
    InfoHash,
    Quality,
    CustomFormatScore,
    SizeBytes,
    Reason,
    PublishedAt,
    GrabAfterAt,
    State,
    CreatedAt,
    UpdatedAt,
    RetryCount,
    FallbackTriggered,
}

#[derive(DeriveIden)]
enum Jobs {
    Id,
    Kind,
    QueueClass,
    DedupKey,
    Priority,
    PayloadJson,
    State,
    ProgressCurrent,
    ProgressTotal,
    ProgressMessage,
    ResultJson,
    ErrorMessage,
    Attempts,
    MaxAttempts,
    RunAfter,
    LeasedUntil,
    CreatedByUserId,
    CreatedAt,
    StartedAt,
    FinishedAt,
}

#[derive(DeriveIden)]
enum OutboxEvents {
    Id,
    Topic,
    DedupKey,
    PayloadJson,
    State,
    Attempts,
    NextAttemptAt,
    LeasedUntil,
    LastError,
    CreatedAt,
}

#[derive(DeriveIden)]
enum DelayProfiles {
    Table,
    Id,
    Name,
    Priority,
    Enabled,
    IsDefault,
    PreferredProtocol,
    UsenetDelayMins,
    TorrentDelayMins,
    FallbackProtocolDelayMins,
    MinUsenetAgeMins,
    BypassIfHighestQuality,
    BypassIfAboveCfScore,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum QualityDefinitions {
    Id,
    QualityName,
    Title,
    MinMbPerMin,
    MaxMbPerMin,
    PreferredMbPerMin,
}

#[derive(DeriveIden)]
enum QualityProfileItems {
    Id,
    QualityProfileId,
    Position,
    QualityName,
    GroupName,
    Allowed,
    MinMbPerMin,
    MaxMbPerMin,
}

#[derive(DeriveIden)]
enum Indexers {
    Table,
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
