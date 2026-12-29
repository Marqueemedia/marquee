use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const TRIGGER_MODE_CHECK: &str = "trigger_mode IN ('scheduled', 'disk_watermark')";
const GRACE_DAYS_CHECK: &str = "grace_days >= 0 AND grace_days <= 90";
const ACTION_KIND_CHECK: &str =
    "action_kind IN ('prune_target', 'downgrade_to_sibling', 'rolling_series_window')";
const CANDIDATE_STATE_CHECK: &str =
    "state IN ('leaving_soon', 'awaiting_downgrade_import', 'executing')";

#[derive(DeriveIden)]
enum MediaServers {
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
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum MediaWatchState {
    Table,
    Id,
    ServerId,
    MediaItemId,
    EpisodeId,
    EpisodeScopeKey,
    UserId,
    ExternalAccountKey,
    PlayCount,
    InProgress,
    LastWatchedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum MediaWatchSyncCursors {
    Table,
    SourceKey,
    LastHistoryEpoch,
    LastFullReconcileAt,
    LastSyncAt,
    LastSyncOk,
    LastError,
}

#[derive(DeriveIden)]
enum RetentionRules {
    Table,
    Id,
    Name,
    Enabled,
    DryRun,
    Priority,
    TriggerMode,
    TriggerFreeGb,
    TargetFreeGb,
    GraceDays,
    ScopeJson,
    ConditionsJson,
    ActionKind,
    KeepUnmonitoredTarget,
    ActionConfigJson,
    AddImportExclusion,
    RespectActiveSeeding,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum RetentionCandidates {
    Table,
    Id,
    RuleId,
    MediaItemId,
    VersionTargetId,
    SeasonNumber,
    EpisodeId,
    State,
    MatchedReasonJson,
    ReclaimableBytes,
    HardlinkedSeeding,
    StagedAt,
    ScheduledActionAt,
    ReplacementTargetId,
}

#[derive(DeriveIden)]
enum RetentionHistory {
    Table,
    Id,
    RuleId,
    RuleName,
    MediaItemId,
    Title,
    MediaType,
    ActionKind,
    FreedBytes,
    FilesRecycled,
    DetailsJson,
    ExecutedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. media_watch_state
        manager
            .create_table(
                Table::create()
                    .table(MediaWatchState::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaWatchState::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::ServerId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::MediaItemId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::EpisodeId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::EpisodeScopeKey)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(ColumnDef::new(MediaWatchState::UserId).char_len(36).null())
                    .col(
                        ColumnDef::new(MediaWatchState::ExternalAccountKey)
                            .string_len(128)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::PlayCount)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::InProgress)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::LastWatchedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchState::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_watch_state_server")
                            .from(MediaWatchState::Table, MediaWatchState::ServerId)
                            .to(MediaServers::Table, MediaServers::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_watch_state_media_item")
                            .from(MediaWatchState::Table, MediaWatchState::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_watch_state_episode")
                            .from(MediaWatchState::Table, MediaWatchState::EpisodeId)
                            .to(Episodes::Table, Episodes::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_watch_state_user")
                            .from(MediaWatchState::Table, MediaWatchState::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("uq_media_watch_state_scope")
                    .unique()
                    .table(MediaWatchState::Table)
                    .col(MediaWatchState::ServerId)
                    .col(MediaWatchState::ExternalAccountKey)
                    .col(MediaWatchState::MediaItemId)
                    .col(MediaWatchState::EpisodeScopeKey)
                    .to_owned(),
            )
            .await?;
        for (name, col) in [
            ("idx_media_watch_state_media", MediaWatchState::MediaItemId),
            ("idx_media_watch_state_episode", MediaWatchState::EpisodeId),
            ("idx_media_watch_state_user", MediaWatchState::UserId),
            (
                "idx_media_watch_state_last_watched",
                MediaWatchState::LastWatchedAt,
            ),
        ] {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(name)
                        .table(MediaWatchState::Table)
                        .col(col)
                        .to_owned(),
                )
                .await?;
        }

        // 2. media_watch_sync_cursors
        manager
            .create_table(
                Table::create()
                    .table(MediaWatchSyncCursors::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaWatchSyncCursors::SourceKey)
                            .string_len(128)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchSyncCursors::LastHistoryEpoch)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchSyncCursors::LastFullReconcileAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchSyncCursors::LastSyncAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaWatchSyncCursors::LastSyncOk)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(ColumnDef::new(MediaWatchSyncCursors::LastError).text().null())
                    .to_owned(),
            )
            .await?;

        // 3. retention_rules
        manager
            .create_table(
                Table::create()
                    .table(RetentionRules::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RetentionRules::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::Name)
                            .string_len(128)
                            .not_null()
                            .unique_key(),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::Enabled)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::DryRun)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::Priority)
                            .integer()
                            .not_null()
                            .default(100),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::TriggerMode)
                            .string_len(32)
                            .not_null()
                            .default("scheduled")
                            .check(Expr::cust(TRIGGER_MODE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::TriggerFreeGb)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::TargetFreeGb)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::GraceDays)
                            .integer()
                            .not_null()
                            .default(14)
                            .check(Expr::cust(GRACE_DAYS_CHECK)),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::ScopeJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::ConditionsJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::ActionKind)
                            .string_len(32)
                            .not_null()
                            .default("prune_target")
                            .check(Expr::cust(ACTION_KIND_CHECK)),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::KeepUnmonitoredTarget)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::ActionConfigJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::AddImportExclusion)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::RespectActiveSeeding)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionRules::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 4. retention_candidates
        manager
            .create_table(
                Table::create()
                    .table(RetentionCandidates::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RetentionCandidates::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::RuleId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::MediaItemId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::VersionTargetId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::SeasonNumber)
                            .integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::EpisodeId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::State)
                            .string_len(32)
                            .not_null()
                            .default("leaving_soon")
                            .check(Expr::cust(CANDIDATE_STATE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::MatchedReasonJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::ReclaimableBytes)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::HardlinkedSeeding)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::StagedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::ScheduledActionAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionCandidates::ReplacementTargetId)
                            .big_integer()
                            .null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_candidates_rule")
                            .from(RetentionCandidates::Table, RetentionCandidates::RuleId)
                            .to(RetentionRules::Table, RetentionRules::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_candidates_media_item")
                            .from(RetentionCandidates::Table, RetentionCandidates::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_candidates_version_target")
                            .from(
                                RetentionCandidates::Table,
                                RetentionCandidates::VersionTargetId,
                            )
                            .to(VersionTargets::Table, VersionTargets::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_candidates_episode")
                            .from(RetentionCandidates::Table, RetentionCandidates::EpisodeId)
                            .to(Episodes::Table, Episodes::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_candidates_replacement_target")
                            .from(
                                RetentionCandidates::Table,
                                RetentionCandidates::ReplacementTargetId,
                            )
                            .to(VersionTargets::Table, VersionTargets::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        for (name, col) in [
            ("idx_retention_candidates_rule", RetentionCandidates::RuleId),
            (
                "idx_retention_candidates_media",
                RetentionCandidates::MediaItemId,
            ),
            (
                "idx_retention_candidates_target",
                RetentionCandidates::VersionTargetId,
            ),
            (
                "idx_retention_candidates_episode",
                RetentionCandidates::EpisodeId,
            ),
            (
                "idx_retention_candidates_replacement",
                RetentionCandidates::ReplacementTargetId,
            ),
        ] {
            manager
                .create_index(
                    Index::create()
                        .if_not_exists()
                        .name(name)
                        .table(RetentionCandidates::Table)
                        .col(col)
                        .to_owned(),
                )
                .await?;
        }
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_retention_candidates_state_sched")
                    .table(RetentionCandidates::Table)
                    .col(RetentionCandidates::State)
                    .col(RetentionCandidates::ScheduledActionAt)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("uq_retention_candidates_target")
                    .table(RetentionCandidates::Table)
                    .col(RetentionCandidates::VersionTargetId)
                    .unique()
                    .to_owned(),
            )
            .await?;

        // 5. retention_history
        manager
            .create_table(
                Table::create()
                    .table(RetentionHistory::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(RetentionHistory::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::RuleId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::RuleName)
                            .string_len(128)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::MediaItemId)
                            .big_integer()
                            .null(),
                    )
                    .col(ColumnDef::new(RetentionHistory::Title).text().not_null())
                    .col(
                        ColumnDef::new(RetentionHistory::MediaType)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::ActionKind)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::FreedBytes)
                            .big_integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::FilesRecycled)
                            .integer()
                            .not_null()
                            .default(0),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::DetailsJson)
                            .text()
                            .not_null()
                            .default("{}"),
                    )
                    .col(
                        ColumnDef::new(RetentionHistory::ExecutedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_history_rule")
                            .from(RetentionHistory::Table, RetentionHistory::RuleId)
                            .to(RetentionRules::Table, RetentionRules::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_retention_history_media_item")
                            .from(RetentionHistory::Table, RetentionHistory::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_retention_history_rule")
                    .table(RetentionHistory::Table)
                    .col(RetentionHistory::RuleId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_retention_history_media")
                    .table(RetentionHistory::Table)
                    .col(RetentionHistory::MediaItemId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_retention_history_executed")
                    .table(RetentionHistory::Table)
                    .col((RetentionHistory::ExecutedAt, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Drop child tables before parent tables.
        manager
            .drop_table(
                Table::drop()
                    .table(RetentionHistory::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(RetentionCandidates::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(RetentionRules::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaWatchSyncCursors::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaWatchState::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
