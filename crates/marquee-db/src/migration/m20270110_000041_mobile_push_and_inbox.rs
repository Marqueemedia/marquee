//! Migration 0041: Mobile push devices, preferences, live activities, and notification inbox.
//!
//! Creates four tables for native companion app notifications (`user_push_devices`,
//! `user_push_preferences`, `user_live_activities`, `user_notifications`) with identical SQLite
//! and PostgreSQL `CHECK` constraints, `VARCHAR(N)` bounds, FK cascades, and query indexes.
//! `down()` drops the four tables in reverse FK order while preserving all existing parent rows.

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const PLATFORM_CHECK: &str = "platform IN ('ios', 'android')";
const TRANSPORT_CHECK: &str = "transport IN ('direct_poll', 'unified_push', 'relay')";
const PUSH_PROVIDER_CHECK: &str = "push_provider IN ('none', 'unified_push', 'apns', 'fcm')";
const APNS_ENV_CHECK: &str = "apns_environment IN ('production', 'sandbox')";
const QUIET_START_CHECK: &str =
    "quiet_hours_start_min IS NULL OR (quiet_hours_start_min >= 0 AND quiet_hours_start_min <= 1439)";
const QUIET_END_CHECK: &str =
    "quiet_hours_end_min IS NULL OR (quiet_hours_end_min >= 0 AND quiet_hours_end_min <= 1439)";
const LIVE_STAGE_CHECK: &str =
    "last_stage IS NULL OR last_stage IN ('queued', 'downloading', 'importing', 'available', 'failed')";
const LIVE_PROGRESS_CHECK: &str =
    "last_progress_pct IS NULL OR (last_progress_pct >= 0 AND last_progress_pct <= 100)";

#[derive(Iden)]
enum Users {
    Table,
    Id,
}

#[derive(Iden)]
enum Sessions {
    Table,
    Id,
}

#[derive(Iden)]
enum VersionTargets {
    Table,
    Id,
}

#[derive(Iden)]
enum Episodes {
    Table,
    Id,
}

#[derive(Iden)]
enum UserPushDevices {
    Table,
    Id,
    UserId,
    SessionId,
    Platform,
    Transport,
    PushProvider,
    ApnsEnvironment,
    EndpointOrTokenEnc,
    E2eP256dhB64,
    E2eAuthSecretEnc,
    AppVersion,
    LastError,
    LastDeliveredAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(Iden)]
enum UserPushPreferences {
    Table,
    UserId,
    Enabled,
    CategoriesJson,
    QuietHoursStartMin,
    QuietHoursEndMin,
    QuietHoursTz,
    UpdatedAt,
}

#[derive(Iden)]
enum UserLiveActivities {
    Table,
    Id,
    UserId,
    DeviceId,
    VersionTargetId,
    EpisodeId,
    PushTokenEnc,
    LastStage,
    LastProgressPct,
    LastPushedAt,
    ExpiresAt,
    CreatedAt,
}

#[derive(Iden)]
enum UserNotifications {
    Table,
    Id,
    UserId,
    Category,
    Title,
    Body,
    DeepLink,
    MetadataJson,
    ReadAt,
    CreatedAt,
}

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

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(UserPushDevices::Table)
                    .if_not_exists()
                    .col(pk_big_id(UserPushDevices::Id))
                    .col(ColumnDef::new(UserPushDevices::UserId).char_len(36).not_null())
                    .col(
                        ColumnDef::new(UserPushDevices::SessionId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::Platform)
                            .string_len(16)
                            .not_null()
                            .check(Expr::cust(PLATFORM_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::Transport)
                            .string_len(24)
                            .not_null()
                            .check(Expr::cust(TRANSPORT_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::PushProvider)
                            .string_len(24)
                            .not_null()
                            .check(Expr::cust(PUSH_PROVIDER_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::ApnsEnvironment)
                            .string_len(16)
                            .not_null()
                            .default("production")
                            .check(Expr::cust(APNS_ENV_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::EndpointOrTokenEnc)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::E2eP256dhB64)
                            .string_len(128)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::E2eAuthSecretEnc)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::AppVersion)
                            .string_len(32)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserPushDevices::LastError)
                            .text()
                            .null(),
                    )
                    .col(col_ts_null(UserPushDevices::LastDeliveredAt))
                    .col(col_ts(UserPushDevices::CreatedAt))
                    .col(col_ts(UserPushDevices::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_push_devices_user")
                            .from(UserPushDevices::Table, UserPushDevices::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_push_devices_session")
                            .from(UserPushDevices::Table, UserPushDevices::SessionId)
                            .to(Sessions::Table, Sessions::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_user_push_devices_user_id")
                    .if_not_exists()
                    .table(UserPushDevices::Table)
                    .col(UserPushDevices::UserId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_user_push_devices_session_id")
                    .if_not_exists()
                    .table(UserPushDevices::Table)
                    .col(UserPushDevices::SessionId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(UserPushPreferences::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserPushPreferences::UserId)
                            .char_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserPushPreferences::Enabled)
                            .boolean()
                            .not_null()
                            .default(true),
                    )
                    .col(
                        ColumnDef::new(UserPushPreferences::CategoriesJson)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserPushPreferences::QuietHoursStartMin)
                            .integer()
                            .null()
                            .check(Expr::cust(QUIET_START_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushPreferences::QuietHoursEndMin)
                            .integer()
                            .null()
                            .check(Expr::cust(QUIET_END_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserPushPreferences::QuietHoursTz)
                            .string_len(64)
                            .null(),
                    )
                    .col(col_ts(UserPushPreferences::UpdatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_push_preferences_user")
                            .from(UserPushPreferences::Table, UserPushPreferences::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(UserLiveActivities::Table)
                    .if_not_exists()
                    .col(pk_big_id(UserLiveActivities::Id))
                    .col(
                        ColumnDef::new(UserLiveActivities::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserLiveActivities::DeviceId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserLiveActivities::VersionTargetId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserLiveActivities::EpisodeId)
                            .big_integer()
                            .null(),
                    )
                    .col(ColumnDef::new(UserLiveActivities::PushTokenEnc).text().not_null())
                    .col(
                        ColumnDef::new(UserLiveActivities::LastStage)
                            .string_len(32)
                            .null()
                            .check(Expr::cust(LIVE_STAGE_CHECK)),
                    )
                    .col(
                        ColumnDef::new(UserLiveActivities::LastProgressPct)
                            .integer()
                            .null()
                            .check(Expr::cust(LIVE_PROGRESS_CHECK)),
                    )
                    .col(col_ts_null(UserLiveActivities::LastPushedAt))
                    .col(col_ts(UserLiveActivities::ExpiresAt))
                    .col(col_ts(UserLiveActivities::CreatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_live_activities_user")
                            .from(UserLiveActivities::Table, UserLiveActivities::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_live_activities_device")
                            .from(UserLiveActivities::Table, UserLiveActivities::DeviceId)
                            .to(UserPushDevices::Table, UserPushDevices::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_live_activities_target")
                            .from(UserLiveActivities::Table, UserLiveActivities::VersionTargetId)
                            .to(VersionTargets::Table, VersionTargets::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_live_activities_episode")
                            .from(UserLiveActivities::Table, UserLiveActivities::EpisodeId)
                            .to(Episodes::Table, Episodes::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_user_live_activities_target_ep")
                    .if_not_exists()
                    .table(UserLiveActivities::Table)
                    .col(UserLiveActivities::VersionTargetId)
                    .col(UserLiveActivities::EpisodeId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_user_live_activities_expires_at")
                    .if_not_exists()
                    .table(UserLiveActivities::Table)
                    .col(UserLiveActivities::ExpiresAt)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_user_live_activities_device_id")
                    .if_not_exists()
                    .table(UserLiveActivities::Table)
                    .col(UserLiveActivities::DeviceId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_user_live_activities_user_id")
                    .if_not_exists()
                    .table(UserLiveActivities::Table)
                    .col(UserLiveActivities::UserId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(UserNotifications::Table)
                    .if_not_exists()
                    .col(pk_big_id(UserNotifications::Id))
                    .col(
                        ColumnDef::new(UserNotifications::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserNotifications::Category)
                            .string_len(48)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserNotifications::Title)
                            .string_len(200)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserNotifications::Body)
                            .string_len(500)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserNotifications::DeepLink)
                            .string_len(255)
                            .null(),
                    )
                    .col(ColumnDef::new(UserNotifications::MetadataJson).text().null())
                    .col(col_ts_null(UserNotifications::ReadAt))
                    .col(col_ts(UserNotifications::CreatedAt))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_notifications_user")
                            .from(UserNotifications::Table, UserNotifications::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_index(
                Index::create()
                    .name("idx_user_notifications_user_read_id")
                    .if_not_exists()
                    .table(UserNotifications::Table)
                    .col(UserNotifications::UserId)
                    .col(UserNotifications::ReadAt)
                    .col(UserNotifications::Id)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_user_notifications_created_at")
                    .if_not_exists()
                    .table(UserNotifications::Table)
                    .col(UserNotifications::CreatedAt)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            Table::drop()
                .table(UserLiveActivities::Table)
                .if_exists()
                .to_owned(),
            Table::drop()
                .table(UserNotifications::Table)
                .if_exists()
                .to_owned(),
            Table::drop()
                .table(UserPushPreferences::Table)
                .if_exists()
                .to_owned(),
            Table::drop()
                .table(UserPushDevices::Table)
                .if_exists()
                .to_owned(),
        ] {
            manager.drop_table(table).await?;
        }
        Ok(())
    }
}
