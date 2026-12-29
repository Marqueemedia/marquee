use sea_orm_migration::{
    prelude::*,
    sea_orm::{ConnectionTrait, DbBackend},
};

#[derive(DeriveMigrationName)]
pub struct Migration;

const ISSUE_CATEGORY_CHECK: &str =
    "category IN ('video', 'audio', 'subtitle', 'wrong_content', 'other')";
const ISSUE_STATUS_CHECK: &str = "status IN ('open', 'remediating', 'resolved', 'dismissed')";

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
enum MediaFiles {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum MediaIssues {
    Table,
    Id,
    MediaItemId,
    VersionTargetId,
    SeasonNumber,
    EpisodeId,
    MediaFileId,
    ReportedByUserId,
    Category,
    Status,
    RemediationKind,
    Description,
    ResolutionNote,
    ResolvedByUserId,
    CreatedAt,
    UpdatedAt,
    ResolvedAt,
}

#[derive(DeriveIden)]
enum MediaIssueWatchers {
    Table,
    IssueId,
    UserId,
    CreatedAt,
}

#[derive(DeriveIden)]
enum MediaIssueComments {
    Table,
    Id,
    IssueId,
    AuthorUserId,
    IsStaffOnly,
    IsStaffAuthor,
    Body,
    CreatedAt,
}

#[derive(DeriveIden)]
enum NotificationChannels {
    Table,
    OnIssueCreated,
    OnIssueResolved,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(MediaIssues::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaIssues::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::MediaItemId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::VersionTargetId)
                            .big_integer()
                            .null(),
                    )
                    .col(ColumnDef::new(MediaIssues::SeasonNumber).integer().null())
                    .col(ColumnDef::new(MediaIssues::EpisodeId).big_integer().null())
                    .col(
                        ColumnDef::new(MediaIssues::MediaFileId)
                            .big_integer()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::ReportedByUserId)
                            .char_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::Category)
                            .string_len(32)
                            .not_null()
                            .check(Expr::cust(ISSUE_CATEGORY_CHECK)),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::Status)
                            .string_len(32)
                            .not_null()
                            .default("open")
                            .check(Expr::cust(ISSUE_STATUS_CHECK)),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::RemediationKind)
                            .string_len(64)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::Description)
                            .string_len(1000)
                            .not_null()
                            .default(""),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::ResolutionNote)
                            .string_len(1000)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::ResolvedByUserId)
                            .char_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssues::ResolvedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_media_item")
                            .from(MediaIssues::Table, MediaIssues::MediaItemId)
                            .to(MediaItems::Table, MediaItems::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_version_target")
                            .from(MediaIssues::Table, MediaIssues::VersionTargetId)
                            .to(VersionTargets::Table, VersionTargets::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_episode")
                            .from(MediaIssues::Table, MediaIssues::EpisodeId)
                            .to(Episodes::Table, Episodes::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_media_file")
                            .from(MediaIssues::Table, MediaIssues::MediaFileId)
                            .to(MediaFiles::Table, MediaFiles::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_reported_by")
                            .from(MediaIssues::Table, MediaIssues::ReportedByUserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::SetNull),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issues_resolved_by")
                            .from(MediaIssues::Table, MediaIssues::ResolvedByUserId)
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
                    .name("idx_media_issues_status_created")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::Status)
                    .col((MediaIssues::CreatedAt, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_issues_media_status")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::MediaItemId)
                    .col(MediaIssues::Status)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_issues_reporter_created")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::ReportedByUserId)
                    .col((MediaIssues::CreatedAt, IndexOrder::Desc))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_issues_version_target")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::VersionTargetId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_issues_episode")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::EpisodeId)
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .if_not_exists()
                    .name("idx_media_issues_media_file")
                    .table(MediaIssues::Table)
                    .col(MediaIssues::MediaFileId)
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(MediaIssueWatchers::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaIssueWatchers::IssueId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueWatchers::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueWatchers::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .primary_key(
                        Index::create()
                            .col(MediaIssueWatchers::IssueId)
                            .col(MediaIssueWatchers::UserId),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issue_watchers_issue")
                            .from(MediaIssueWatchers::Table, MediaIssueWatchers::IssueId)
                            .to(MediaIssues::Table, MediaIssues::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issue_watchers_user")
                            .from(MediaIssueWatchers::Table, MediaIssueWatchers::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .create_table(
                Table::create()
                    .table(MediaIssueComments::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(MediaIssueComments::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::IssueId)
                            .big_integer()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::AuthorUserId)
                            .char_len(36)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::IsStaffOnly)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::IsStaffAuthor)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::Body)
                            .string_len(1000)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(MediaIssueComments::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issue_comments_issue")
                            .from(MediaIssueComments::Table, MediaIssueComments::IssueId)
                            .to(MediaIssues::Table, MediaIssues::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_media_issue_comments_author")
                            .from(MediaIssueComments::Table, MediaIssueComments::AuthorUserId)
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
                    .name("idx_media_issue_comments_issue_created")
                    .table(MediaIssueComments::Table)
                    .col(MediaIssueComments::IssueId)
                    .col(MediaIssueComments::CreatedAt)
                    .to_owned(),
            )
            .await?;

        if !manager
            .has_column("notification_channels", "on_issue_created")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(NotificationChannels::Table)
                        .add_column(
                            ColumnDef::new(NotificationChannels::OnIssueCreated)
                                .boolean()
                                .not_null()
                                .default(false)
                                .to_owned(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("notification_channels", "on_issue_resolved")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(NotificationChannels::Table)
                        .add_column(
                            ColumnDef::new(NotificationChannels::OnIssueResolved)
                                .boolean()
                                .not_null()
                                .default(false)
                                .to_owned(),
                        )
                        .to_owned(),
                )
                .await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for col in ["on_issue_resolved", "on_issue_created"] {
            if manager.has_column("notification_channels", col).await? {
                match db.get_database_backend() {
                    DbBackend::Postgres => {
                        db.execute_unprepared(&format!(
                            "ALTER TABLE notification_channels DROP COLUMN IF EXISTS {col};"
                        ))
                        .await?;
                    }
                    DbBackend::Sqlite => {
                        db.execute_unprepared(&format!(
                            "ALTER TABLE notification_channels DROP COLUMN {col};"
                        ))
                        .await?;
                    }
                    _ => {}
                }
            }
        }

        manager
            .drop_table(
                Table::drop()
                    .table(MediaIssueComments::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaIssueWatchers::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(MediaIssues::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
