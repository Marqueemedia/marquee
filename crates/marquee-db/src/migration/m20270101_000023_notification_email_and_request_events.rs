//! Migration 0023: Widen `notification_channels.channel_type` for `email` and add dedicated `on_request_*` triggers.
//!
//! Widens `notification_channels.channel_type` CHECK constraint to include `'email'` and adds
//! `on_request_pending`, `on_request_approved`, `on_request_declined`, and `on_request_available`
//! booleans identically on both SQLite (via `run_sqlite_table_rebuild`, preserving `UNIQUE(name)`
//! and all columns/defaults) and PostgreSQL (`ALTER TABLE`). Existing channels are backfilled from
//! the legacy `on_grab`/`on_import` mapping so current request alerts continue working uninterrupted.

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
enum NotificationChannels {
    Id,
    Name,
    ChannelType,
    Enabled,
    AllowInsecureTls,
    OnGrab,
    OnImport,
    OnUpgrade,
    OnRename,
    OnDelete,
    OnDownloadFailed,
    OnHealthIssue,
    OnRequestPending,
    OnRequestApproved,
    OnRequestDeclined,
    OnRequestAvailable,
    ConfigJson,
    SecretConfigEnc,
    LastStatus,
    LastError,
    LastSentAt,
    CreatedAt,
    UpdatedAt,
}

fn build_notification_channels_table(
    table_name: &str,
    check_expr: &'static str,
    include_request_cols: bool,
) -> TableCreateStatement {
    let mut table = Table::create();
    table
        .table(Alias::new(table_name))
        .col(pk_big_id(NotificationChannels::Id))
        .col(
            ColumnDef::new(NotificationChannels::Name)
                .string_len(128)
                .not_null()
                .unique_key(),
        )
        .col(
            ColumnDef::new(NotificationChannels::ChannelType)
                .string_len(32)
                .not_null(),
        )
        .col(
            ColumnDef::new(NotificationChannels::Enabled)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(
            ColumnDef::new(NotificationChannels::AllowInsecureTls)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnGrab)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnImport)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnUpgrade)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnRename)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnDelete)
                .boolean()
                .not_null()
                .default(false),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnDownloadFailed)
                .boolean()
                .not_null()
                .default(true),
        )
        .col(
            ColumnDef::new(NotificationChannels::OnHealthIssue)
                .boolean()
                .not_null()
                .default(true),
        );

    if include_request_cols {
        table
            .col(
                ColumnDef::new(NotificationChannels::OnRequestPending)
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .col(
                ColumnDef::new(NotificationChannels::OnRequestApproved)
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .col(
                ColumnDef::new(NotificationChannels::OnRequestDeclined)
                    .boolean()
                    .not_null()
                    .default(false),
            )
            .col(
                ColumnDef::new(NotificationChannels::OnRequestAvailable)
                    .boolean()
                    .not_null()
                    .default(false),
            );
    }

    table
        .col(
            ColumnDef::new(NotificationChannels::ConfigJson)
                .text()
                .not_null()
                .default("{}"),
        )
        .col(
            ColumnDef::new(NotificationChannels::SecretConfigEnc)
                .text()
                .null(),
        )
        .col(
            ColumnDef::new(NotificationChannels::LastStatus)
                .string_len(32)
                .null(),
        )
        .col(ColumnDef::new(NotificationChannels::LastError).text().null())
        .col(col_ts_null(NotificationChannels::LastSentAt))
        .col(col_ts(NotificationChannels::CreatedAt))
        .col(col_ts(NotificationChannels::UpdatedAt))
        .check(Expr::cust(check_expr))
        .to_owned()
}

const OLD_COLUMNS: &str = "id, name, channel_type, enabled, allow_insecure_tls, on_grab, on_import, \
    on_upgrade, on_rename, on_delete, on_download_failed, on_health_issue, config_json, \
    secret_config_enc, last_status, last_error, last_sent_at, created_at, updated_at";

const NEW_COLUMNS: &str = "id, name, channel_type, enabled, allow_insecure_tls, on_grab, on_import, \
    on_upgrade, on_rename, on_delete, on_download_failed, on_health_issue, \
    on_request_pending, on_request_approved, on_request_declined, on_request_available, \
    config_json, secret_config_enc, last_status, last_error, last_sent_at, created_at, updated_at";

const NEW_SELECT_BACKFILL: &str = "id, name, channel_type, enabled, allow_insecure_tls, on_grab, on_import, \
    on_upgrade, on_rename, on_delete, on_download_failed, on_health_issue, \
    (on_grab OR on_import), (on_grab OR on_import), (on_grab OR on_import), on_import, \
    config_json, secret_config_enc, last_status, last_error, last_sent_at, created_at, updated_at";

const WIDE_CHECK: &str = "channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook', 'apprise', 'custom_script', 'email')";
const NARROW_CHECK: &str = "channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook', 'apprise', 'custom_script')";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        match manager.get_database_backend() {
            DbBackend::Postgres => {
                db.execute_unprepared(
                    r#"
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'notification_channels'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%channel_type%'
                        LOOP
                            EXECUTE format('ALTER TABLE notification_channels DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE notification_channels
                        ADD CONSTRAINT chk_notification_channels_channel_type
                        CHECK (channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook', 'apprise', 'custom_script', 'email'));
                    ALTER TABLE notification_channels
                        ADD COLUMN on_request_pending BOOLEAN NOT NULL DEFAULT FALSE,
                        ADD COLUMN on_request_approved BOOLEAN NOT NULL DEFAULT FALSE,
                        ADD COLUMN on_request_declined BOOLEAN NOT NULL DEFAULT FALSE,
                        ADD COLUMN on_request_available BOOLEAN NOT NULL DEFAULT FALSE;
                    UPDATE notification_channels
                        SET on_request_pending = (on_grab OR on_import),
                            on_request_approved = (on_grab OR on_import),
                            on_request_declined = (on_grab OR on_import),
                            on_request_available = on_import;
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["notification_channels"], || async {
                    manager
                        .create_table(build_notification_channels_table(
                            "notification_channels_new",
                            WIDE_CHECK,
                            true,
                        ))
                        .await?;

                    db.execute_unprepared(&format!(
                        "INSERT INTO notification_channels_new ({NEW_COLUMNS}) \
                         SELECT {NEW_SELECT_BACKFILL} FROM notification_channels;"
                    ))
                    .await?;

                    db.execute_unprepared("DROP TABLE notification_channels;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE notification_channels_new RENAME TO notification_channels;",
                    )
                    .await?;
                    Ok(())
                })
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
                db.execute_unprepared(
                    "DELETE FROM notification_channels WHERE channel_type = 'email';",
                )
                .await?;
                db.execute_unprepared(
                    r#"
                    ALTER TABLE notification_channels
                        DROP COLUMN IF EXISTS on_request_pending,
                        DROP COLUMN IF EXISTS on_request_approved,
                        DROP COLUMN IF EXISTS on_request_declined,
                        DROP COLUMN IF EXISTS on_request_available;
                    DO $$
                    DECLARE
                        c record;
                    BEGIN
                        FOR c IN
                            SELECT conname
                            FROM pg_constraint
                            WHERE conrelid = 'notification_channels'::regclass
                              AND contype = 'c'
                              AND pg_get_constraintdef(oid) LIKE '%channel_type%'
                        LOOP
                            EXECUTE format('ALTER TABLE notification_channels DROP CONSTRAINT %I', c.conname);
                        END LOOP;
                    END $$;
                    ALTER TABLE notification_channels
                        ADD CONSTRAINT chk_notification_channels_channel_type
                        CHECK (channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook', 'apprise', 'custom_script'));
                    "#,
                )
                .await?;
            }
            DbBackend::Sqlite => {
                run_sqlite_table_rebuild(db, &["notification_channels"], || async {
                    manager
                        .create_table(build_notification_channels_table(
                            "notification_channels_old",
                            NARROW_CHECK,
                            false,
                        ))
                        .await?;

                    db.execute_unprepared(&format!(
                        "INSERT INTO notification_channels_old ({OLD_COLUMNS}) \
                         SELECT {OLD_COLUMNS} FROM notification_channels \
                         WHERE channel_type != 'email';"
                    ))
                    .await?;

                    db.execute_unprepared("DROP TABLE notification_channels;")
                        .await?;
                    db.execute_unprepared(
                        "ALTER TABLE notification_channels_old RENAME TO notification_channels;",
                    )
                    .await?;
                    Ok(())
                })
                .await?;
            }
            _ => {}
        }
        Ok(())
    }
}
