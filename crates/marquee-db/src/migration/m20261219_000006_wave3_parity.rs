use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 1. profile_sync_sources: selected_profiles_json, last_etag, sync_policy (Audit 12 P1-1)
        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .add_column(
                        ColumnDef::new(ProfileSyncSources::SelectedProfilesJson)
                            .text()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .add_column(ColumnDef::new(ProfileSyncSources::LastEtag).text().null())
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .add_column(
                        ColumnDef::new(ProfileSyncSources::SyncPolicy)
                            .string_len(32)
                            .not_null()
                            .default("overwrite"),
                    )
                    .to_owned(),
            )
            .await?;

        // 2. quality_profiles: external_slug (Audit 12 P2-4)
        manager
            .alter_table(
                Table::alter()
                    .table(QualityProfiles::Table)
                    .add_column(ColumnDef::new(QualityProfiles::ExternalSlug).text().null())
                    .to_owned(),
            )
            .await?;

        // 3. custom_formats: trash_scores_json (Audit 12 P1-3)
        manager
            .alter_table(
                Table::alter()
                    .table(CustomFormats::Table)
                    .add_column(ColumnDef::new(CustomFormats::TrashScoresJson).text().null())
                    .to_owned(),
            )
            .await?;

        // 4. movie_details: collection_checked_at (Audit 15 P0-2)
        manager
            .alter_table(
                Table::alter()
                    .table(MovieDetails::Table)
                    .add_column(
                        ColumnDef::new(MovieDetails::CollectionCheckedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        // 5. media_items: metadata_refresh_failed_at (Audit 15 P1-5)
        manager
            .alter_table(
                Table::alter()
                    .table(MediaItems::Table)
                    .add_column(
                        ColumnDef::new(MediaItems::MetadataRefreshFailedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .to_owned(),
            )
            .await?;

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(MediaItems::Table)
                    .drop_column(MediaItems::MetadataRefreshFailedAt)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(MovieDetails::Table)
                    .drop_column(MovieDetails::CollectionCheckedAt)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(CustomFormats::Table)
                    .drop_column(CustomFormats::TrashScoresJson)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(QualityProfiles::Table)
                    .drop_column(QualityProfiles::ExternalSlug)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .drop_column(ProfileSyncSources::SyncPolicy)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .drop_column(ProfileSyncSources::LastEtag)
                    .to_owned(),
            )
            .await?;

        manager
            .alter_table(
                Table::alter()
                    .table(ProfileSyncSources::Table)
                    .drop_column(ProfileSyncSources::SelectedProfilesJson)
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}

#[derive(DeriveIden)]
enum ProfileSyncSources {
    Table,
    SelectedProfilesJson,
    LastEtag,
    SyncPolicy,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    ExternalSlug,
}

#[derive(DeriveIden)]
enum CustomFormats {
    Table,
    TrashScoresJson,
}

#[derive(DeriveIden)]
enum MovieDetails {
    Table,
    CollectionCheckedAt,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    MetadataRefreshFailedAt,
}
