use sea_orm_migration::{prelude::*, sea_query::Expr};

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

async fn create_idx(
    manager: &SchemaManager<'_>,
    name: &str,
    table: impl IntoTableRef,
    cols: Vec<DynIden>,
) -> Result<(), DbErr> {
    let mut idx = Index::create();
    idx.if_not_exists().name(name).table(table);
    for col in cols {
        idx.col(col);
    }
    manager.create_index(idx).await
}

async fn create_unique_idx(
    manager: &SchemaManager<'_>,
    name: &str,
    table: impl IntoTableRef,
    cols: Vec<DynIden>,
) -> Result<(), DbErr> {
    let mut idx = Index::create();
    idx.if_not_exists().name(name).table(table).unique();
    for col in cols {
        idx.col(col);
    }
    manager.create_index(idx).await
}

struct TagJoinSpec<T, EC, TC, TT, TID> {
    table: T,
    entity_col: EC,
    tag_col: TC,
    target_table: TT,
    target_id_col: TID,
    prefix: &'static str,
}

async fn create_tag_join_table<T, EC, TC, TT, TID>(
    manager: &SchemaManager<'_>,
    spec: TagJoinSpec<T, EC, TC, TT, TID>,
) -> Result<(), DbErr>
where
    T: IntoTableRef + Copy,
    EC: IntoIden + Copy,
    TC: IntoIden + Copy,
    TT: IntoTableRef,
    TID: IntoIden,
{
    let fk_entity = format!("fk_{}_entity", spec.prefix);
    let fk_tag = format!("fk_{}_tag", spec.prefix);
    let idx_tag = format!("idx_{}_tag_id", spec.prefix);

    manager
        .create_table(
            Table::create()
                .table(spec.table)
                .if_not_exists()
                .col(ColumnDef::new(spec.entity_col).big_integer().not_null())
                .col(ColumnDef::new(spec.tag_col).big_integer().not_null())
                .primary_key(Index::create().col(spec.entity_col).col(spec.tag_col))
                .foreign_key(
                    ForeignKey::create()
                        .name(fk_entity)
                        .from(spec.table, spec.entity_col)
                        .to(spec.target_table, spec.target_id_col)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name(fk_tag)
                        .from(spec.table, spec.tag_col)
                        .to(Tags::Table, Tags::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    create_idx(manager, &idx_tag, spec.table, vec![spec.tag_col.into_iden()]).await
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        create_auth_tables(manager).await?;
        create_quality_base_tables(manager).await?;
        create_library_tables(manager).await?;
        create_catalog_tables(manager).await?;
        create_target_and_file_tables(manager).await?;
        create_tags_and_early_joins(manager).await?;
        create_acquisition_and_policy_tables(manager).await?;
        create_integration_and_job_tables(manager).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let drop_order: &[&str] = &[
            "http_metadata_cache",
            "outbox_events",
            "jobs",
            "job_schedules",
            "notification_channels",
            "media_servers",
            "activity_history",
            "download_blocklist",
            "pending_delayed_grab_episodes",
            "pending_delayed_grabs",
            "active_download_claims",
            "tracked_download_episodes",
            "tracked_downloads",
            "release_profile_tags",
            "delay_profile_tags",
            "download_client_tags",
            "indexer_tags",
            "release_profiles",
            "indexers",
            "remote_path_mappings",
            "download_clients",
            "library_default_tags",
            "version_target_tags",
            "tags",
            "import_exclusions",
            "media_file_episodes",
            "media_files",
            "version_target_episodes",
            "version_targets",
            "anime_id_mappings",
            "episodes",
            "seasons",
            "media_item_genres",
            "genres",
            "media_aliases",
            "media_external_ids",
            "series_details",
            "movie_details",
            "collection_parts",
            "media_items",
            "collections",
            "virtual_libraries",
            "root_folders",
            "libraries",
            "delay_profiles",
            "profile_sync_sources",
            "quality_profile_format_scores",
            "custom_formats",
            "quality_profile_items",
            "quality_profiles",
            "quality_definitions",
            "audit_logs",
            "settings",
            "api_keys",
            "sessions",
            "user_identities",
            "user_permission_overrides",
            "user_roles",
            "role_permissions",
            "roles",
            "users",
        ];

        for name in drop_order {
            manager
                .drop_table(Table::drop().table(Alias::new(*name)).if_exists().to_owned())
                .await?;
        }
        Ok(())
    }
}

async fn create_auth_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 1. users
    manager
        .create_table(
            Table::create()
                .table(Users::Table)
                .if_not_exists()
                .col(ColumnDef::new(Users::Id).char_len(36).not_null().primary_key())
                .col(ColumnDef::new(Users::Username).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(Users::Email).string_len(255).null().unique_key())
                .col(ColumnDef::new(Users::PasswordHash).text().null())
                .col(ColumnDef::new(Users::Disabled).boolean().not_null().default(false))
                .col(ColumnDef::new(Users::PreferencesJson).text().not_null().default("{}"))
                .col(col_ts(Users::CreatedAt))
                .col(col_ts(Users::UpdatedAt))
                .to_owned(),
        )
        .await?;

    // 2. roles
    manager
        .create_table(
            Table::create()
                .table(Roles::Table)
                .if_not_exists()
                .col(pk_big_id(Roles::Id))
                .col(ColumnDef::new(Roles::Name).string_len(64).not_null().unique_key())
                .col(ColumnDef::new(Roles::Description).text().not_null().default(""))
                .col(ColumnDef::new(Roles::IsSystem).boolean().not_null().default(false))
                .col(col_ts(Roles::CreatedAt))
                .col(col_ts(Roles::UpdatedAt))
                .to_owned(),
        )
        .await?;

    // 3. role_permissions
    manager
        .create_table(
            Table::create()
                .table(RolePermissions::Table)
                .if_not_exists()
                .col(ColumnDef::new(RolePermissions::RoleId).big_integer().not_null())
                .col(ColumnDef::new(RolePermissions::Permission).string_len(64).not_null())
                .primary_key(Index::create().col(RolePermissions::RoleId).col(RolePermissions::Permission))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_role_permissions_role")
                        .from(RolePermissions::Table, RolePermissions::RoleId)
                        .to(Roles::Table, Roles::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    // 4. user_roles
    manager
        .create_table(
            Table::create()
                .table(UserRoles::Table)
                .if_not_exists()
                .col(ColumnDef::new(UserRoles::UserId).char_len(36).not_null())
                .col(ColumnDef::new(UserRoles::RoleId).big_integer().not_null())
                .col(ColumnDef::new(UserRoles::Source).string_len(32).not_null().default("local"))
                .primary_key(
                    Index::create()
                        .col(UserRoles::UserId)
                        .col(UserRoles::RoleId)
                        .col(UserRoles::Source),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_user_roles_user")
                        .from(UserRoles::Table, UserRoles::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_user_roles_role")
                        .from(UserRoles::Table, UserRoles::RoleId)
                        .to(Roles::Table, Roles::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_user_roles_role_id", UserRoles::Table, vec![UserRoles::RoleId.into_iden()]).await?;

    // 5. user_permission_overrides
    manager
        .create_table(
            Table::create()
                .table(UserPermissionOverrides::Table)
                .if_not_exists()
                .col(ColumnDef::new(UserPermissionOverrides::UserId).char_len(36).not_null())
                .col(ColumnDef::new(UserPermissionOverrides::Permission).string_len(64).not_null())
                .col(ColumnDef::new(UserPermissionOverrides::Effect).string_len(16).not_null())
                .primary_key(
                    Index::create()
                        .col(UserPermissionOverrides::UserId)
                        .col(UserPermissionOverrides::Permission),
                )
                .check(Expr::cust("effect IN ('grant', 'deny')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_user_perm_overrides_user")
                        .from(UserPermissionOverrides::Table, UserPermissionOverrides::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    // 6. user_identities
    manager
        .create_table(
            Table::create()
                .table(UserIdentities::Table)
                .if_not_exists()
                .col(pk_big_id(UserIdentities::Id))
                .col(ColumnDef::new(UserIdentities::UserId).char_len(36).not_null())
                .col(ColumnDef::new(UserIdentities::Provider).string_len(32).not_null())
                .col(ColumnDef::new(UserIdentities::ProviderSubject).string_len(255).not_null())
                .col(ColumnDef::new(UserIdentities::MetadataJson).text().null())
                .col(col_ts(UserIdentities::CreatedAt))
                .col(col_ts(UserIdentities::UpdatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_user_identities_user")
                        .from(UserIdentities::Table, UserIdentities::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_user_identities_provider_subject",
        UserIdentities::Table,
        vec![
            UserIdentities::Provider.into_iden(),
            UserIdentities::ProviderSubject.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_user_identities_user_id",
        UserIdentities::Table,
        vec![UserIdentities::UserId.into_iden()],
    )
    .await?;

    // 7. sessions
    manager
        .create_table(
            Table::create()
                .table(Sessions::Table)
                .if_not_exists()
                .col(ColumnDef::new(Sessions::Id).char_len(36).not_null().primary_key())
                .col(ColumnDef::new(Sessions::UserId).char_len(36).not_null())
                .col(ColumnDef::new(Sessions::TokenHash).string_len(64).not_null().unique_key())
                .col(ColumnDef::new(Sessions::UserAgent).text().null())
                .col(ColumnDef::new(Sessions::IpAddress).string_len(64).null())
                .col(col_ts(Sessions::ExpiresAt))
                .col(col_ts(Sessions::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_sessions_user")
                        .from(Sessions::Table, Sessions::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_sessions_user_id", Sessions::Table, vec![Sessions::UserId.into_iden()]).await?;
    create_idx(manager, "idx_sessions_expires_at", Sessions::Table, vec![Sessions::ExpiresAt.into_iden()]).await?;

    // 8. api_keys
    manager
        .create_table(
            Table::create()
                .table(ApiKeys::Table)
                .if_not_exists()
                .col(pk_big_id(ApiKeys::Id))
                .col(ColumnDef::new(ApiKeys::UserId).char_len(36).not_null())
                .col(ColumnDef::new(ApiKeys::Name).string_len(128).not_null())
                .col(ColumnDef::new(ApiKeys::KeyPrefix).string_len(16).not_null())
                .col(ColumnDef::new(ApiKeys::KeyHash).string_len(64).not_null().unique_key())
                .col(ColumnDef::new(ApiKeys::ScopesJson).text().null())
                .col(col_ts_null(ApiKeys::LastUsedAt))
                .col(col_ts(ApiKeys::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_api_keys_user")
                        .from(ApiKeys::Table, ApiKeys::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_api_keys_user_id", ApiKeys::Table, vec![ApiKeys::UserId.into_iden()]).await?;

    // 9. settings
    manager
        .create_table(
            Table::create()
                .table(Settings::Table)
                .if_not_exists()
                .col(ColumnDef::new(Settings::Key).string_len(128).not_null().primary_key())
                .col(ColumnDef::new(Settings::SchemaVersion).integer().not_null().default(1))
                .col(ColumnDef::new(Settings::ValueText).text().not_null())
                .col(ColumnDef::new(Settings::Encrypted).boolean().not_null().default(false))
                .col(col_ts(Settings::UpdatedAt))
                .to_owned(),
        )
        .await?;

    // 10. audit_logs
    manager
        .create_table(
            Table::create()
                .table(AuditLogs::Table)
                .if_not_exists()
                .col(pk_big_id(AuditLogs::Id))
                .col(ColumnDef::new(AuditLogs::UserId).char_len(36).null())
                .col(ColumnDef::new(AuditLogs::EventType).string_len(64).not_null())
                .col(ColumnDef::new(AuditLogs::Provider).string_len(32).null())
                .col(ColumnDef::new(AuditLogs::IpAddress).string_len(64).null())
                .col(ColumnDef::new(AuditLogs::UserAgent).text().null())
                .col(ColumnDef::new(AuditLogs::DetailsJson).text().null())
                .col(col_ts(AuditLogs::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_audit_logs_user")
                        .from(AuditLogs::Table, AuditLogs::UserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_audit_logs_created_at", AuditLogs::Table, vec![AuditLogs::CreatedAt.into_iden()]).await?;
    create_idx(
        manager,
        "idx_audit_logs_user_created",
        AuditLogs::Table,
        vec![AuditLogs::UserId.into_iden(), AuditLogs::CreatedAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_audit_logs_event_created",
        AuditLogs::Table,
        vec![AuditLogs::EventType.into_iden(), AuditLogs::CreatedAt.into_iden()],
    )
    .await?;

    Ok(())
}

async fn create_quality_base_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 11. quality_definitions
    manager
        .create_table(
            Table::create()
                .table(QualityDefinitions::Table)
                .if_not_exists()
                .col(pk_big_id(QualityDefinitions::Id))
                .col(ColumnDef::new(QualityDefinitions::QualityName).string_len(64).not_null().unique_key())
                .col(ColumnDef::new(QualityDefinitions::Title).string_len(64).not_null())
                .col(ColumnDef::new(QualityDefinitions::MinMbPerMin).double().not_null())
                .col(ColumnDef::new(QualityDefinitions::MaxMbPerMin).double().null())
                .col(ColumnDef::new(QualityDefinitions::PreferredMbPerMin).double().null())
                .to_owned(),
        )
        .await?;

    // 12. quality_profiles
    manager
        .create_table(
            Table::create()
                .table(QualityProfiles::Table)
                .if_not_exists()
                .col(pk_big_id(QualityProfiles::Id))
                .col(ColumnDef::new(QualityProfiles::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(QualityProfiles::MediaType).string_len(16).not_null())
                .col(ColumnDef::new(QualityProfiles::Mode).string_len(16).not_null().default("advanced"))
                .col(ColumnDef::new(QualityProfiles::UpgradeAllowed).boolean().not_null().default(true))
                .col(ColumnDef::new(QualityProfiles::CutoffQuality).string_len(64).not_null())
                .col(ColumnDef::new(QualityProfiles::MinFormatScore).integer().not_null().default(0))
                .col(ColumnDef::new(QualityProfiles::CutoffFormatScore).integer().not_null().default(0))
                .col(ColumnDef::new(QualityProfiles::MinUpgradeIncrement).integer().not_null().default(1))
                .col(ColumnDef::new(QualityProfiles::SimpleConfigJson).text().null())
                .col(ColumnDef::new(QualityProfiles::Source).string_len(32).not_null().default("custom"))
                .col(ColumnDef::new(QualityProfiles::ExternalId).string_len(128).null())
                .col(col_ts(QualityProfiles::CreatedAt))
                .col(col_ts(QualityProfiles::UpdatedAt))
                .check(Expr::cust("media_type IN ('any', 'movie', 'series', 'anime')"))
                .check(Expr::cust("mode IN ('simple', 'advanced')"))
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_quality_profiles_source_ext",
        QualityProfiles::Table,
        vec![
            QualityProfiles::Source.into_iden(),
            QualityProfiles::ExternalId.into_iden(),
        ],
    )
    .await?;

    // 13. quality_profile_items
    manager
        .create_table(
            Table::create()
                .table(QualityProfileItems::Table)
                .if_not_exists()
                .col(pk_big_id(QualityProfileItems::Id))
                .col(ColumnDef::new(QualityProfileItems::QualityProfileId).big_integer().not_null())
                .col(ColumnDef::new(QualityProfileItems::Position).integer().not_null())
                .col(ColumnDef::new(QualityProfileItems::QualityName).string_len(64).not_null())
                .col(ColumnDef::new(QualityProfileItems::GroupName).string_len(64).null())
                .col(ColumnDef::new(QualityProfileItems::Allowed).boolean().not_null().default(true))
                .col(ColumnDef::new(QualityProfileItems::MinMbPerMin).double().null())
                .col(ColumnDef::new(QualityProfileItems::MaxMbPerMin).double().null())
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_qp_items_profile")
                        .from(QualityProfileItems::Table, QualityProfileItems::QualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_qp_items_profile_quality",
        QualityProfileItems::Table,
        vec![
            QualityProfileItems::QualityProfileId.into_iden(),
            QualityProfileItems::QualityName.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_qp_items_profile_pos",
        QualityProfileItems::Table,
        vec![
            QualityProfileItems::QualityProfileId.into_iden(),
            QualityProfileItems::Position.into_iden(),
        ],
    )
    .await?;

    // 14. custom_formats
    manager
        .create_table(
            Table::create()
                .table(CustomFormats::Table)
                .if_not_exists()
                .col(pk_big_id(CustomFormats::Id))
                .col(ColumnDef::new(CustomFormats::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(CustomFormats::Description).text().null())
                .col(ColumnDef::new(CustomFormats::IncludeWhenRenaming).boolean().not_null().default(false))
                .col(ColumnDef::new(CustomFormats::ConditionsJson).text().not_null())
                .col(ColumnDef::new(CustomFormats::Source).string_len(32).not_null().default("custom"))
                .col(ColumnDef::new(CustomFormats::ExternalId).string_len(128).null())
                .col(col_ts(CustomFormats::CreatedAt))
                .col(col_ts(CustomFormats::UpdatedAt))
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_custom_formats_source_ext",
        CustomFormats::Table,
        vec![
            CustomFormats::Source.into_iden(),
            CustomFormats::ExternalId.into_iden(),
        ],
    )
    .await?;

    // 15. quality_profile_format_scores
    manager
        .create_table(
            Table::create()
                .table(QualityProfileFormatScores::Table)
                .if_not_exists()
                .col(ColumnDef::new(QualityProfileFormatScores::QualityProfileId).big_integer().not_null())
                .col(ColumnDef::new(QualityProfileFormatScores::CustomFormatId).big_integer().not_null())
                .col(ColumnDef::new(QualityProfileFormatScores::Score).integer().not_null())
                .primary_key(
                    Index::create()
                        .col(QualityProfileFormatScores::QualityProfileId)
                        .col(QualityProfileFormatScores::CustomFormatId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_qp_scores_profile")
                        .from(
                            QualityProfileFormatScores::Table,
                            QualityProfileFormatScores::QualityProfileId,
                        )
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_qp_scores_cf")
                        .from(
                            QualityProfileFormatScores::Table,
                            QualityProfileFormatScores::CustomFormatId,
                        )
                        .to(CustomFormats::Table, CustomFormats::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_qp_format_scores_cf",
        QualityProfileFormatScores::Table,
        vec![QualityProfileFormatScores::CustomFormatId.into_iden()],
    )
    .await?;

    // 16. profile_sync_sources
    manager
        .create_table(
            Table::create()
                .table(ProfileSyncSources::Table)
                .if_not_exists()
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
                .to_owned(),
        )
        .await?;

    // 17. delay_profiles
    manager
        .create_table(
            Table::create()
                .table(DelayProfiles::Table)
                .if_not_exists()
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
                .check(Expr::cust("preferred_protocol IN ('usenet', 'torrent', 'none')"))
                .to_owned(),
        )
        .await?;
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_delay_profiles_single_default \
             ON delay_profiles (is_default) \
             WHERE is_default = TRUE",
        )
        .await?;

    Ok(())
}

async fn create_library_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 18. libraries
    manager
        .create_table(
            Table::create()
                .table(Libraries::Table)
                .if_not_exists()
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
                .check(Expr::cust("scan_quality_profile_mode IN ('none', 'library_default', 'explicit')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_libraries_default_qp")
                        .from(Libraries::Table, Libraries::DefaultQualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_libraries_scan_qp")
                        .from(Libraries::Table, Libraries::ScanQualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_libraries_default_qp",
        Libraries::Table,
        vec![Libraries::DefaultQualityProfileId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_libraries_scan_qp",
        Libraries::Table,
        vec![Libraries::ScanQualityProfileId.into_iden()],
    )
    .await?;

    // 19. root_folders
    manager
        .create_table(
            Table::create()
                .table(RootFolders::Table)
                .if_not_exists()
                .col(pk_big_id(RootFolders::Id))
                .col(ColumnDef::new(RootFolders::LibraryId).big_integer().not_null())
                .col(ColumnDef::new(RootFolders::Path).string_len(512).not_null().unique_key())
                .col(ColumnDef::new(RootFolders::IsDefault).boolean().not_null().default(false))
                .col(col_ts(RootFolders::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_root_folders_library")
                        .from(RootFolders::Table, RootFolders::LibraryId)
                        .to(Libraries::Table, Libraries::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_root_folders_library_id",
        RootFolders::Table,
        vec![RootFolders::LibraryId.into_iden()],
    )
    .await?;
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_root_folders_default_per_library \
             ON root_folders (library_id) \
             WHERE is_default = TRUE",
        )
        .await?;

    // 20. virtual_libraries
    manager
        .create_table(
            Table::create()
                .table(VirtualLibraries::Table)
                .if_not_exists()
                .col(pk_big_id(VirtualLibraries::Id))
                .col(ColumnDef::new(VirtualLibraries::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(VirtualLibraries::MediaType).string_len(16).not_null())
                .col(ColumnDef::new(VirtualLibraries::RulesJson).text().not_null())
                .col(ColumnDef::new(VirtualLibraries::Enabled).boolean().not_null().default(true))
                .col(col_ts(VirtualLibraries::CreatedAt))
                .col(col_ts(VirtualLibraries::UpdatedAt))
                .check(Expr::cust("media_type IN ('any', 'movie', 'series', 'anime')"))
                .to_owned(),
        )
        .await?;

    Ok(())
}

async fn create_catalog_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 21. collections
    manager
        .create_table(
            Table::create()
                .table(Collections::Table)
                .if_not_exists()
                .col(pk_big_id(Collections::Id))
                .col(ColumnDef::new(Collections::TmdbId).integer().not_null().unique_key())
                .col(ColumnDef::new(Collections::Title).string_len(255).not_null())
                .col(ColumnDef::new(Collections::Overview).text().null())
                .col(ColumnDef::new(Collections::PosterUrl).text().null())
                .col(ColumnDef::new(Collections::BackdropUrl).text().null())
                .col(ColumnDef::new(Collections::Monitored).boolean().not_null().default(false))
                .col(ColumnDef::new(Collections::LibraryId).big_integer().null())
                .col(ColumnDef::new(Collections::RootFolderId).big_integer().null())
                .col(ColumnDef::new(Collections::QualityProfileId).big_integer().null())
                .col(ColumnDef::new(Collections::MinimumAvailability).string_len(32).not_null().default("released"))
                .col(ColumnDef::new(Collections::SearchOnAdd).boolean().not_null().default(false))
                .col(col_ts_null(Collections::LastSyncedAt))
                .col(col_ts(Collections::CreatedAt))
                .col(col_ts(Collections::UpdatedAt))
                .check(Expr::cust("minimum_availability IN ('announced', 'in_cinemas', 'released')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_collections_library")
                        .from(Collections::Table, Collections::LibraryId)
                        .to(Libraries::Table, Libraries::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_collections_root_folder")
                        .from(Collections::Table, Collections::RootFolderId)
                        .to(RootFolders::Table, RootFolders::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_collections_quality_profile")
                        .from(Collections::Table, Collections::QualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_collections_library",
        Collections::Table,
        vec![Collections::LibraryId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_collections_rf",
        Collections::Table,
        vec![Collections::RootFolderId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_collections_qp",
        Collections::Table,
        vec![Collections::QualityProfileId.into_iden()],
    )
    .await?;

    // 22. media_items
    manager
        .create_table(
            Table::create()
                .table(MediaItems::Table)
                .if_not_exists()
                .col(pk_big_id(MediaItems::Id))
                .col(ColumnDef::new(MediaItems::MediaType).string_len(16).not_null())
                .col(ColumnDef::new(MediaItems::Title).string_len(255).not_null())
                .col(ColumnDef::new(MediaItems::SortTitle).string_len(255).not_null())
                .col(ColumnDef::new(MediaItems::Year).integer().null())
                .col(ColumnDef::new(MediaItems::Overview).text().null())
                .col(ColumnDef::new(MediaItems::Status).string_len(32).not_null().default("unknown"))
                .col(ColumnDef::new(MediaItems::PosterUrl).text().null())
                .col(ColumnDef::new(MediaItems::BackdropUrl).text().null())
                .col(ColumnDef::new(MediaItems::RuntimeMins).integer().null())
                .col(ColumnDef::new(MediaItems::ContentRating).string_len(32).null())
                .col(ColumnDef::new(MediaItems::OriginalLanguage).string_len(32).null())
                .col(ColumnDef::new(MediaItems::CollectionId).big_integer().null())
                .col(col_ts_null(MediaItems::LastMetadataSyncAt))
                .col(col_ts(MediaItems::CreatedAt))
                .col(col_ts(MediaItems::UpdatedAt))
                .check(Expr::cust("media_type IN ('movie', 'series', 'anime')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_items_collection")
                        .from(MediaItems::Table, MediaItems::CollectionId)
                        .to(Collections::Table, Collections::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_media_items_type_sort",
        MediaItems::Table,
        vec![MediaItems::MediaType.into_iden(), MediaItems::SortTitle.into_iden()],
    )
    .await?;
    create_idx(manager, "idx_media_items_sort_title", MediaItems::Table, vec![MediaItems::SortTitle.into_iden()]).await?;
    create_idx(manager, "idx_media_items_year", MediaItems::Table, vec![MediaItems::Year.into_iden()]).await?;
    create_idx(manager, "idx_media_items_collection", MediaItems::Table, vec![MediaItems::CollectionId.into_iden()]).await?;
    create_idx(manager, "idx_media_items_created", MediaItems::Table, vec![MediaItems::CreatedAt.into_iden()]).await?;

    // 23. collection_parts
    manager
        .create_table(
            Table::create()
                .table(CollectionParts::Table)
                .if_not_exists()
                .col(ColumnDef::new(CollectionParts::CollectionId).big_integer().not_null())
                .col(ColumnDef::new(CollectionParts::TmdbMovieId).integer().not_null())
                .col(ColumnDef::new(CollectionParts::Title).string_len(255).not_null())
                .col(ColumnDef::new(CollectionParts::Year).integer().null())
                .col(ColumnDef::new(CollectionParts::PosterUrl).text().null())
                .col(ColumnDef::new(CollectionParts::ReleaseDate).string_len(32).null())
                .col(ColumnDef::new(CollectionParts::MediaItemId).big_integer().null())
                .primary_key(
                    Index::create()
                        .col(CollectionParts::CollectionId)
                        .col(CollectionParts::TmdbMovieId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_collection_parts_collection")
                        .from(CollectionParts::Table, CollectionParts::CollectionId)
                        .to(Collections::Table, Collections::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_collection_parts_media_item")
                        .from(CollectionParts::Table, CollectionParts::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_collection_parts_media_item",
        CollectionParts::Table,
        vec![CollectionParts::MediaItemId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_collection_parts_tmdb",
        CollectionParts::Table,
        vec![CollectionParts::TmdbMovieId.into_iden()],
    )
    .await?;

    // 24. movie_details
    manager
        .create_table(
            Table::create()
                .table(MovieDetails::Table)
                .if_not_exists()
                .col(ColumnDef::new(MovieDetails::MediaItemId).big_integer().not_null().primary_key())
                .col(ColumnDef::new(MovieDetails::InCinemasDate).string_len(32).null())
                .col(ColumnDef::new(MovieDetails::DigitalReleaseDate).string_len(32).null())
                .col(ColumnDef::new(MovieDetails::PhysicalReleaseDate).string_len(32).null())
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_movie_details_media_item")
                        .from(MovieDetails::Table, MovieDetails::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_movie_details_cinemas", MovieDetails::Table, vec![MovieDetails::InCinemasDate.into_iden()]).await?;
    create_idx(manager, "idx_movie_details_digital", MovieDetails::Table, vec![MovieDetails::DigitalReleaseDate.into_iden()]).await?;
    create_idx(manager, "idx_movie_details_physical", MovieDetails::Table, vec![MovieDetails::PhysicalReleaseDate.into_iden()]).await?;

    // 25. series_details
    manager
        .create_table(
            Table::create()
                .table(SeriesDetails::Table)
                .if_not_exists()
                .col(ColumnDef::new(SeriesDetails::MediaItemId).big_integer().not_null().primary_key())
                .col(ColumnDef::new(SeriesDetails::SeriesType).string_len(16).not_null().default("standard"))
                .col(ColumnDef::new(SeriesDetails::BroadcastType).string_len(32).null())
                .col(ColumnDef::new(SeriesDetails::NetworkName).string_len(128).null())
                .col(ColumnDef::new(SeriesDetails::EpisodeOrdering).string_len(32).not_null().default("tmdb_aired"))
                .col(ColumnDef::new(SeriesDetails::TmdbEpisodeGroupId).string_len(64).null())
                .check(Expr::cust("series_type IN ('standard', 'daily', 'anime')"))
                .check(Expr::cust("episode_ordering IN ('tmdb_aired', 'tmdb_episode_group', 'absolute', 'tvdb_aired')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_series_details_media_item")
                        .from(SeriesDetails::Table, SeriesDetails::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;

    // 26. media_external_ids
    manager
        .create_table(
            Table::create()
                .table(MediaExternalIds::Table)
                .if_not_exists()
                .col(pk_big_id(MediaExternalIds::Id))
                .col(ColumnDef::new(MediaExternalIds::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(MediaExternalIds::Provider).string_len(32).not_null())
                .col(ColumnDef::new(MediaExternalIds::ExternalId).string_len(64).not_null())
                .check(Expr::cust(
                    "provider IN ('tmdb_movie', 'tmdb_tv', 'tvdb', 'imdb', 'tvmaze', 'anilist', 'anidb', 'mal')",
                ))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_external_ids_item")
                        .from(MediaExternalIds::Table, MediaExternalIds::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_media_external_ids_provider_ext",
        MediaExternalIds::Table,
        vec![
            MediaExternalIds::Provider.into_iden(),
            MediaExternalIds::ExternalId.into_iden(),
        ],
    )
    .await?;
    create_unique_idx(
        manager,
        "uq_media_external_ids_item_provider",
        MediaExternalIds::Table,
        vec![
            MediaExternalIds::MediaItemId.into_iden(),
            MediaExternalIds::Provider.into_iden(),
        ],
    )
    .await?;

    // 27. media_aliases
    manager
        .create_table(
            Table::create()
                .table(MediaAliases::Table)
                .if_not_exists()
                .col(pk_big_id(MediaAliases::Id))
                .col(ColumnDef::new(MediaAliases::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(MediaAliases::Alias).string_len(255).not_null())
                .col(ColumnDef::new(MediaAliases::NormalizedAlias).string_len(255).not_null())
                .col(ColumnDef::new(MediaAliases::Language).string_len(32).null())
                .col(ColumnDef::new(MediaAliases::Source).string_len(32).not_null().default("metadata"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_aliases_item")
                        .from(MediaAliases::Table, MediaAliases::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_media_aliases_normalized",
        MediaAliases::Table,
        vec![MediaAliases::NormalizedAlias.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_media_aliases_item",
        MediaAliases::Table,
        vec![MediaAliases::MediaItemId.into_iden()],
    )
    .await?;

    // 28. genres
    manager
        .create_table(
            Table::create()
                .table(Genres::Table)
                .if_not_exists()
                .col(pk_big_id(Genres::Id))
                .col(ColumnDef::new(Genres::Name).string_len(64).not_null().unique_key())
                .to_owned(),
        )
        .await?;

    // 29. media_item_genres
    manager
        .create_table(
            Table::create()
                .table(MediaItemGenres::Table)
                .if_not_exists()
                .col(ColumnDef::new(MediaItemGenres::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(MediaItemGenres::GenreId).big_integer().not_null())
                .primary_key(
                    Index::create()
                        .col(MediaItemGenres::MediaItemId)
                        .col(MediaItemGenres::GenreId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_item_genres_item")
                        .from(MediaItemGenres::Table, MediaItemGenres::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_item_genres_genre")
                        .from(MediaItemGenres::Table, MediaItemGenres::GenreId)
                        .to(Genres::Table, Genres::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_media_item_genres_genre",
        MediaItemGenres::Table,
        vec![
            MediaItemGenres::GenreId.into_iden(),
            MediaItemGenres::MediaItemId.into_iden(),
        ],
    )
    .await?;

    // 30. seasons
    manager
        .create_table(
            Table::create()
                .table(Seasons::Table)
                .if_not_exists()
                .col(pk_big_id(Seasons::Id))
                .col(ColumnDef::new(Seasons::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(Seasons::SeasonNumber).integer().not_null())
                .col(ColumnDef::new(Seasons::Name).string_len(255).null())
                .col(ColumnDef::new(Seasons::Overview).text().null())
                .col(ColumnDef::new(Seasons::PosterUrl).text().null())
                .col(ColumnDef::new(Seasons::AirDate).string_len(32).null())
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_seasons_media_item")
                        .from(Seasons::Table, Seasons::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_seasons_item_number",
        Seasons::Table,
        vec![Seasons::MediaItemId.into_iden(), Seasons::SeasonNumber.into_iden()],
    )
    .await?;

    // 31. episodes
    manager
        .create_table(
            Table::create()
                .table(Episodes::Table)
                .if_not_exists()
                .col(pk_big_id(Episodes::Id))
                .col(ColumnDef::new(Episodes::MediaItemId).big_integer().not_null())
                .col(ColumnDef::new(Episodes::SeasonId).big_integer().not_null())
                .col(ColumnDef::new(Episodes::SeasonNumber).integer().not_null())
                .col(ColumnDef::new(Episodes::EpisodeNumber).integer().not_null())
                .col(ColumnDef::new(Episodes::AbsoluteNumber).integer().null())
                .col(ColumnDef::new(Episodes::SceneSeasonNumber).integer().null())
                .col(ColumnDef::new(Episodes::SceneEpisodeNumber).integer().null())
                .col(ColumnDef::new(Episodes::SceneAbsoluteNumber).integer().null())
                .col(ColumnDef::new(Episodes::Title).string_len(255).null())
                .col(ColumnDef::new(Episodes::Overview).text().null())
                .col(ColumnDef::new(Episodes::AirDate).string_len(32).null())
                .col(col_ts_null(Episodes::AirTimestamp))
                .col(ColumnDef::new(Episodes::RuntimeMins).integer().null())
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_episodes_media_item")
                        .from(Episodes::Table, Episodes::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_episodes_season")
                        .from(Episodes::Table, Episodes::SeasonId)
                        .to(Seasons::Table, Seasons::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_episodes_item_season_ep",
        Episodes::Table,
        vec![
            Episodes::MediaItemId.into_iden(),
            Episodes::SeasonNumber.into_iden(),
            Episodes::EpisodeNumber.into_iden(),
        ],
    )
    .await?;
    create_idx(manager, "idx_episodes_season_id", Episodes::Table, vec![Episodes::SeasonId.into_iden()]).await?;
    create_idx(manager, "idx_episodes_air_date", Episodes::Table, vec![Episodes::AirDate.into_iden()]).await?;
    create_idx(manager, "idx_episodes_air_ts", Episodes::Table, vec![Episodes::AirTimestamp.into_iden()]).await?;
    create_idx(
        manager,
        "idx_episodes_item_abs",
        Episodes::Table,
        vec![Episodes::MediaItemId.into_iden(), Episodes::AbsoluteNumber.into_iden()],
    )
    .await?;

    // 32. anime_id_mappings
    manager
        .create_table(
            Table::create()
                .table(AnimeIdMappings::Table)
                .if_not_exists()
                .col(pk_big_id(AnimeIdMappings::Id))
                .col(ColumnDef::new(AnimeIdMappings::AnilistId).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::AnidbId).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::MalId).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::TmdbId).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::TvdbId).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::ImdbId).string_len(32).null())
                .col(ColumnDef::new(AnimeIdMappings::MediaType).string_len(32).not_null())
                .col(ColumnDef::new(AnimeIdMappings::SeasonTmdb).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::SeasonTvdb).integer().null())
                .col(ColumnDef::new(AnimeIdMappings::Source).string_len(32).not_null())
                .col(col_ts(AnimeIdMappings::UpdatedAt))
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_anime_map_anilist", AnimeIdMappings::Table, vec![AnimeIdMappings::AnilistId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_anidb", AnimeIdMappings::Table, vec![AnimeIdMappings::AnidbId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_mal", AnimeIdMappings::Table, vec![AnimeIdMappings::MalId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_tmdb", AnimeIdMappings::Table, vec![AnimeIdMappings::TmdbId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_tvdb", AnimeIdMappings::Table, vec![AnimeIdMappings::TvdbId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_imdb", AnimeIdMappings::Table, vec![AnimeIdMappings::ImdbId.into_iden()]).await?;
    create_idx(manager, "idx_anime_map_source", AnimeIdMappings::Table, vec![AnimeIdMappings::Source.into_iden()]).await?;

    Ok(())
}

async fn create_target_and_file_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 33. version_targets
    manager
        .create_table(
            Table::create()
                .table(VersionTargets::Table)
                .if_not_exists()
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
                .check(Expr::cust("minimum_availability IN ('announced', 'in_cinemas', 'released')"))
                .check(Expr::cust("source_kind IN ('manual', 'scan', 'collection', 'arr_api')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_media_item")
                        .from(VersionTargets::Table, VersionTargets::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_library")
                        .from(VersionTargets::Table, VersionTargets::LibraryId)
                        .to(Libraries::Table, Libraries::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_root_folder")
                        .from(VersionTargets::Table, VersionTargets::RootFolderId)
                        .to(RootFolders::Table, RootFolders::Id)
                        .on_delete(ForeignKeyAction::Restrict),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vt_quality_profile")
                        .from(VersionTargets::Table, VersionTargets::QualityProfileId)
                        .to(QualityProfiles::Table, QualityProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_vt_library_item",
        VersionTargets::Table,
        vec![VersionTargets::LibraryId.into_iden(), VersionTargets::MediaItemId.into_iden()],
    )
    .await?;
    create_idx(manager, "idx_vt_media_item", VersionTargets::Table, vec![VersionTargets::MediaItemId.into_iden()]).await?;
    create_idx(manager, "idx_vt_root_folder", VersionTargets::Table, vec![VersionTargets::RootFolderId.into_iden()]).await?;
    create_idx(manager, "idx_vt_quality_profile", VersionTargets::Table, vec![VersionTargets::QualityProfileId.into_iden()]).await?;
    create_idx(
        manager,
        "idx_vt_wanted_missing",
        VersionTargets::Table,
        vec![
            VersionTargets::Monitored.into_iden(),
            VersionTargets::MissingMonitoredCount.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_vt_wanted_cutoff",
        VersionTargets::Table,
        vec![
            VersionTargets::Monitored.into_iden(),
            VersionTargets::CutoffMet.into_iden(),
            VersionTargets::FileCount.into_iden(),
        ],
    )
    .await?;

    // 34. version_target_episodes
    manager
        .create_table(
            Table::create()
                .table(VersionTargetEpisodes::Table)
                .if_not_exists()
                .col(ColumnDef::new(VersionTargetEpisodes::VersionTargetId).big_integer().not_null())
                .col(ColumnDef::new(VersionTargetEpisodes::EpisodeId).big_integer().not_null())
                .col(ColumnDef::new(VersionTargetEpisodes::Monitored).boolean().not_null().default(true))
                .col(ColumnDef::new(VersionTargetEpisodes::HasFile).boolean().not_null().default(false))
                .col(ColumnDef::new(VersionTargetEpisodes::CutoffMet).boolean().not_null().default(false))
                .primary_key(
                    Index::create()
                        .col(VersionTargetEpisodes::VersionTargetId)
                        .col(VersionTargetEpisodes::EpisodeId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vte_target")
                        .from(VersionTargetEpisodes::Table, VersionTargetEpisodes::VersionTargetId)
                        .to(VersionTargets::Table, VersionTargets::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_vte_episode")
                        .from(VersionTargetEpisodes::Table, VersionTargetEpisodes::EpisodeId)
                        .to(Episodes::Table, Episodes::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_vte_missing",
        VersionTargetEpisodes::Table,
        vec![
            VersionTargetEpisodes::VersionTargetId.into_iden(),
            VersionTargetEpisodes::Monitored.into_iden(),
            VersionTargetEpisodes::HasFile.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_vte_cutoff",
        VersionTargetEpisodes::Table,
        vec![
            VersionTargetEpisodes::VersionTargetId.into_iden(),
            VersionTargetEpisodes::Monitored.into_iden(),
            VersionTargetEpisodes::CutoffMet.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_vte_episode",
        VersionTargetEpisodes::Table,
        vec![VersionTargetEpisodes::EpisodeId.into_iden()],
    )
    .await?;

    // 35. media_files
    manager
        .create_table(
            Table::create()
                .table(MediaFiles::Table)
                .if_not_exists()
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
                .col(col_ts(MediaFiles::DiscoveredAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_media_files_target")
                        .from(MediaFiles::Table, MediaFiles::VersionTargetId)
                        .to(VersionTargets::Table, VersionTargets::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_media_files_target_path",
        MediaFiles::Table,
        vec![
            MediaFiles::VersionTargetId.into_iden(),
            MediaFiles::RelativePath.into_iden(),
        ],
    )
    .await?;

    // 36. media_file_episodes
    manager
        .create_table(
            Table::create()
                .table(MediaFileEpisodes::Table)
                .if_not_exists()
                .col(ColumnDef::new(MediaFileEpisodes::MediaFileId).big_integer().not_null())
                .col(ColumnDef::new(MediaFileEpisodes::EpisodeId).big_integer().not_null())
                .primary_key(
                    Index::create()
                        .col(MediaFileEpisodes::MediaFileId)
                        .col(MediaFileEpisodes::EpisodeId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_mfe_media_file")
                        .from(MediaFileEpisodes::Table, MediaFileEpisodes::MediaFileId)
                        .to(MediaFiles::Table, MediaFiles::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_mfe_episode")
                        .from(MediaFileEpisodes::Table, MediaFileEpisodes::EpisodeId)
                        .to(Episodes::Table, Episodes::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_mfe_episode_id",
        MediaFileEpisodes::Table,
        vec![MediaFileEpisodes::EpisodeId.into_iden()],
    )
    .await?;

    // 37. import_exclusions
    manager
        .create_table(
            Table::create()
                .table(ImportExclusions::Table)
                .if_not_exists()
                .col(pk_big_id(ImportExclusions::Id))
                .col(ColumnDef::new(ImportExclusions::MediaType).string_len(16).not_null())
                .col(ColumnDef::new(ImportExclusions::TmdbId).integer().not_null())
                .col(ColumnDef::new(ImportExclusions::Title).string_len(255).not_null())
                .col(ColumnDef::new(ImportExclusions::Year).integer().null())
                .col(col_ts(ImportExclusions::CreatedAt))
                .check(Expr::cust("media_type IN ('movie', 'series', 'anime')"))
                .to_owned(),
        )
        .await?;
    create_unique_idx(
        manager,
        "uq_import_exclusions_type_tmdb",
        ImportExclusions::Table,
        vec![
            ImportExclusions::MediaType.into_iden(),
            ImportExclusions::TmdbId.into_iden(),
        ],
    )
    .await?;

    Ok(())
}

async fn create_tags_and_early_joins(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 38. tags
    manager
        .create_table(
            Table::create()
                .table(Tags::Table)
                .if_not_exists()
                .col(pk_big_id(Tags::Id))
                .col(ColumnDef::new(Tags::Name).string_len(64).not_null().unique_key())
                .col(col_ts(Tags::CreatedAt))
                .to_owned(),
        )
        .await?;

    // 39. version_target_tags
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: VersionTargetTags::Table,
            entity_col: VersionTargetTags::VersionTargetId,
            tag_col: VersionTargetTags::TagId,
            target_table: VersionTargets::Table,
            target_id_col: VersionTargets::Id,
            prefix: "vt_tags",
        },
    )
    .await?;

    // 40. library_default_tags
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: LibraryDefaultTags::Table,
            entity_col: LibraryDefaultTags::LibraryId,
            tag_col: LibraryDefaultTags::TagId,
            target_table: Libraries::Table,
            target_id_col: Libraries::Id,
            prefix: "lib_tags",
        },
    )
    .await?;

    Ok(())
}

async fn create_acquisition_and_policy_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 41. download_clients
    manager
        .create_table(
            Table::create()
                .table(DownloadClients::Table)
                .if_not_exists()
                .col(pk_big_id(DownloadClients::Id))
                .col(ColumnDef::new(DownloadClients::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(DownloadClients::ClientType).string_len(32).not_null())
                .col(ColumnDef::new(DownloadClients::Protocol).string_len(16).not_null())
                .col(ColumnDef::new(DownloadClients::BaseUrl).string_len(512).not_null())
                .col(ColumnDef::new(DownloadClients::Username).string_len(128).null())
                .col(ColumnDef::new(DownloadClients::SecretEnc).text().null())
                .col(ColumnDef::new(DownloadClients::CategoryMovies).string_len(64).not_null().default("movies"))
                .col(ColumnDef::new(DownloadClients::CategoryTv).string_len(64).not_null().default("tv"))
                .col(ColumnDef::new(DownloadClients::CategoryAnime).string_len(64).not_null().default("anime"))
                .col(ColumnDef::new(DownloadClients::Priority).integer().not_null().default(1))
                .col(ColumnDef::new(DownloadClients::Enabled).boolean().not_null().default(true))
                .col(ColumnDef::new(DownloadClients::RemoveCompleted).boolean().not_null().default(true))
                .col(ColumnDef::new(DownloadClients::RemoveFailed).boolean().not_null().default(true))
                .col(ColumnDef::new(DownloadClients::AddPaused).boolean().not_null().default(false))
                .col(ColumnDef::new(DownloadClients::IgnoreTlsErrors).boolean().not_null().default(false))
                .col(ColumnDef::new(DownloadClients::SeedRelocatePath).string_len(512).null())
                .col(ColumnDef::new(DownloadClients::LastError).text().null())
                .col(col_ts_null(DownloadClients::LastCheckedAt))
                .col(col_ts(DownloadClients::CreatedAt))
                .col(col_ts(DownloadClients::UpdatedAt))
                .check(Expr::cust(
                    "client_type IN ('qbittorrent', 'transmission', 'deluge', 'rtorrent', 'sabnzbd', 'nzbget', 'torrent_blackhole', 'usenet_blackhole')",
                ))
                .check(Expr::cust("protocol IN ('torrent', 'usenet')"))
                .to_owned(),
        )
        .await?;

    // 42. remote_path_mappings
    manager
        .create_table(
            Table::create()
                .table(RemotePathMappings::Table)
                .if_not_exists()
                .col(pk_big_id(RemotePathMappings::Id))
                .col(ColumnDef::new(RemotePathMappings::Host).string_len(255).not_null())
                .col(ColumnDef::new(RemotePathMappings::RemotePath).string_len(512).not_null())
                .col(ColumnDef::new(RemotePathMappings::LocalPath).string_len(512).not_null())
                .col(col_ts(RemotePathMappings::CreatedAt))
                .col(col_ts(RemotePathMappings::UpdatedAt))
                .to_owned(),
        )
        .await?;

    // 43. indexers
    manager
        .create_table(
            Table::create()
                .table(Indexers::Table)
                .if_not_exists()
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
                .check(Expr::cust("freeleech_mode IN ('none', 'prefer', 'only')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_indexers_download_client")
                        .from(Indexers::Table, Indexers::DownloadClientId)
                        .to(DownloadClients::Table, DownloadClients::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_indexers_dc",
        Indexers::Table,
        vec![Indexers::DownloadClientId.into_iden()],
    )
    .await?;

    // 44. release_profiles
    manager
        .create_table(
            Table::create()
                .table(ReleaseProfiles::Table)
                .if_not_exists()
                .col(pk_big_id(ReleaseProfiles::Id))
                .col(ColumnDef::new(ReleaseProfiles::Name).string_len(128).not_null())
                .col(ColumnDef::new(ReleaseProfiles::Enabled).boolean().not_null().default(true))
                .col(ColumnDef::new(ReleaseProfiles::RequiredJson).text().not_null().default("[]"))
                .col(ColumnDef::new(ReleaseProfiles::IgnoredJson).text().not_null().default("[]"))
                .col(ColumnDef::new(ReleaseProfiles::IndexerId).big_integer().null())
                .col(col_ts(ReleaseProfiles::CreatedAt))
                .col(col_ts(ReleaseProfiles::UpdatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_release_profiles_indexer")
                        .from(ReleaseProfiles::Table, ReleaseProfiles::IndexerId)
                        .to(Indexers::Table, Indexers::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_release_profiles_idx",
        ReleaseProfiles::Table,
        vec![ReleaseProfiles::IndexerId.into_iden()],
    )
    .await?;

    // 45-48. Tag joins for indexers, download_clients, delay_profiles, release_profiles
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: IndexerTags::Table,
            entity_col: IndexerTags::IndexerId,
            tag_col: IndexerTags::TagId,
            target_table: Indexers::Table,
            target_id_col: Indexers::Id,
            prefix: "indexer_tags",
        },
    )
    .await?;
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: DownloadClientTags::Table,
            entity_col: DownloadClientTags::DownloadClientId,
            tag_col: DownloadClientTags::TagId,
            target_table: DownloadClients::Table,
            target_id_col: DownloadClients::Id,
            prefix: "dc_tags",
        },
    )
    .await?;
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: DelayProfileTags::Table,
            entity_col: DelayProfileTags::DelayProfileId,
            tag_col: DelayProfileTags::TagId,
            target_table: DelayProfiles::Table,
            target_id_col: DelayProfiles::Id,
            prefix: "dp_tags",
        },
    )
    .await?;
    create_tag_join_table(
        manager,
        TagJoinSpec {
            table: ReleaseProfileTags::Table,
            entity_col: ReleaseProfileTags::ReleaseProfileId,
            tag_col: ReleaseProfileTags::TagId,
            target_table: ReleaseProfiles::Table,
            target_id_col: ReleaseProfiles::Id,
            prefix: "rp_tags",
        },
    )
    .await?;

    // 49. tracked_downloads
    manager
        .create_table(
            Table::create()
                .table(TrackedDownloads::Table)
                .if_not_exists()
                .col(pk_big_id(TrackedDownloads::Id))
                .col(ColumnDef::new(TrackedDownloads::ClientId).big_integer().not_null())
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
                ))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_td_client")
                        .from(TrackedDownloads::Table, TrackedDownloads::ClientId)
                        .to(DownloadClients::Table, DownloadClients::Id)
                        .on_delete(ForeignKeyAction::Restrict),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_td_indexer")
                        .from(TrackedDownloads::Table, TrackedDownloads::IndexerId)
                        .to(Indexers::Table, Indexers::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_td_media_item")
                        .from(TrackedDownloads::Table, TrackedDownloads::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_td_target")
                        .from(TrackedDownloads::Table, TrackedDownloads::VersionTargetId)
                        .to(VersionTargets::Table, VersionTargets::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_td_state", TrackedDownloads::Table, vec![TrackedDownloads::State.into_iden()]).await?;
    create_idx(
        manager,
        "idx_td_client_ext",
        TrackedDownloads::Table,
        vec![
            TrackedDownloads::ClientId.into_iden(),
            TrackedDownloads::ExternalId.into_iden(),
        ],
    )
    .await?;
    create_idx(manager, "idx_td_target", TrackedDownloads::Table, vec![TrackedDownloads::VersionTargetId.into_iden()]).await?;
    create_idx(manager, "idx_td_item", TrackedDownloads::Table, vec![TrackedDownloads::MediaItemId.into_iden()]).await?;
    create_idx(manager, "idx_td_indexer", TrackedDownloads::Table, vec![TrackedDownloads::IndexerId.into_iden()]).await?;

    // 50. tracked_download_episodes
    manager
        .create_table(
            Table::create()
                .table(TrackedDownloadEpisodes::Table)
                .if_not_exists()
                .col(ColumnDef::new(TrackedDownloadEpisodes::TrackedDownloadId).big_integer().not_null())
                .col(ColumnDef::new(TrackedDownloadEpisodes::EpisodeId).big_integer().not_null())
                .primary_key(
                    Index::create()
                        .col(TrackedDownloadEpisodes::TrackedDownloadId)
                        .col(TrackedDownloadEpisodes::EpisodeId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_tde_td")
                        .from(TrackedDownloadEpisodes::Table, TrackedDownloadEpisodes::TrackedDownloadId)
                        .to(TrackedDownloads::Table, TrackedDownloads::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_tde_episode")
                        .from(TrackedDownloadEpisodes::Table, TrackedDownloadEpisodes::EpisodeId)
                        .to(Episodes::Table, Episodes::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_td_episodes_ep",
        TrackedDownloadEpisodes::Table,
        vec![TrackedDownloadEpisodes::EpisodeId.into_iden()],
    )
    .await?;

    // 51. active_download_claims
    manager
        .create_table(
            Table::create()
                .table(ActiveDownloadClaims::Table)
                .if_not_exists()
                .col(ColumnDef::new(ActiveDownloadClaims::ClaimKey).string_len(128).not_null().primary_key())
                .col(ColumnDef::new(ActiveDownloadClaims::TrackedDownloadId).big_integer().not_null())
                .col(col_ts(ActiveDownloadClaims::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_adc_td")
                        .from(ActiveDownloadClaims::Table, ActiveDownloadClaims::TrackedDownloadId)
                        .to(TrackedDownloads::Table, TrackedDownloads::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_adc_tracked_id",
        ActiveDownloadClaims::Table,
        vec![ActiveDownloadClaims::TrackedDownloadId.into_iden()],
    )
    .await?;

    // 52. pending_delayed_grabs
    manager
        .create_table(
            Table::create()
                .table(PendingDelayedGrabs::Table)
                .if_not_exists()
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
                .check(Expr::cust("protocol IN ('torrent', 'usenet')"))
                .check(Expr::cust("state IN ('pending', 'grabbed', 'superseded', 'cancelled')"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdg_delay_profile")
                        .from(PendingDelayedGrabs::Table, PendingDelayedGrabs::DelayProfileId)
                        .to(DelayProfiles::Table, DelayProfiles::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdg_media_item")
                        .from(PendingDelayedGrabs::Table, PendingDelayedGrabs::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdg_target")
                        .from(PendingDelayedGrabs::Table, PendingDelayedGrabs::VersionTargetId)
                        .to(VersionTargets::Table, VersionTargets::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdg_indexer")
                        .from(PendingDelayedGrabs::Table, PendingDelayedGrabs::IndexerId)
                        .to(Indexers::Table, Indexers::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_pdg_state_grab_after",
        PendingDelayedGrabs::Table,
        vec![
            PendingDelayedGrabs::State.into_iden(),
            PendingDelayedGrabs::GrabAfterAt.into_iden(),
        ],
    )
    .await?;
    create_idx(
        manager,
        "idx_pdg_target",
        PendingDelayedGrabs::Table,
        vec![PendingDelayedGrabs::VersionTargetId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_pdg_media_item",
        PendingDelayedGrabs::Table,
        vec![PendingDelayedGrabs::MediaItemId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_pdg_delay_profile",
        PendingDelayedGrabs::Table,
        vec![PendingDelayedGrabs::DelayProfileId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_pdg_indexer",
        PendingDelayedGrabs::Table,
        vec![PendingDelayedGrabs::IndexerId.into_iden()],
    )
    .await?;

    // 53. pending_delayed_grab_episodes
    manager
        .create_table(
            Table::create()
                .table(PendingDelayedGrabEpisodes::Table)
                .if_not_exists()
                .col(ColumnDef::new(PendingDelayedGrabEpisodes::PendingGrabId).big_integer().not_null())
                .col(ColumnDef::new(PendingDelayedGrabEpisodes::EpisodeId).big_integer().not_null())
                .primary_key(
                    Index::create()
                        .col(PendingDelayedGrabEpisodes::PendingGrabId)
                        .col(PendingDelayedGrabEpisodes::EpisodeId),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdge_grab")
                        .from(PendingDelayedGrabEpisodes::Table, PendingDelayedGrabEpisodes::PendingGrabId)
                        .to(PendingDelayedGrabs::Table, PendingDelayedGrabs::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_pdge_episode")
                        .from(PendingDelayedGrabEpisodes::Table, PendingDelayedGrabEpisodes::EpisodeId)
                        .to(Episodes::Table, Episodes::Id)
                        .on_delete(ForeignKeyAction::Cascade),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_pdg_episodes_ep",
        PendingDelayedGrabEpisodes::Table,
        vec![PendingDelayedGrabEpisodes::EpisodeId.into_iden()],
    )
    .await?;

    // 54. download_blocklist
    manager
        .create_table(
            Table::create()
                .table(DownloadBlocklist::Table)
                .if_not_exists()
                .col(pk_big_id(DownloadBlocklist::Id))
                .col(ColumnDef::new(DownloadBlocklist::MediaItemId).big_integer().null())
                .col(ColumnDef::new(DownloadBlocklist::IndexerName).string_len(128).null())
                .col(ColumnDef::new(DownloadBlocklist::Protocol).string_len(16).not_null())
                .col(ColumnDef::new(DownloadBlocklist::ReleaseTitle).string_len(512).not_null())
                .col(ColumnDef::new(DownloadBlocklist::DownloadId).string_len(255).null())
                .col(ColumnDef::new(DownloadBlocklist::Reason).text().not_null())
                .col(col_ts(DownloadBlocklist::CreatedAt))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_blocklist_media_item")
                        .from(DownloadBlocklist::Table, DownloadBlocklist::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_blocklist_media_item",
        DownloadBlocklist::Table,
        vec![DownloadBlocklist::MediaItemId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_blocklist_created",
        DownloadBlocklist::Table,
        vec![DownloadBlocklist::CreatedAt.into_iden()],
    )
    .await?;

    // 55. activity_history
    manager
        .create_table(
            Table::create()
                .table(ActivityHistory::Table)
                .if_not_exists()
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
                ))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_history_media_item")
                        .from(ActivityHistory::Table, ActivityHistory::MediaItemId)
                        .to(MediaItems::Table, MediaItems::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_history_target")
                        .from(ActivityHistory::Table, ActivityHistory::VersionTargetId)
                        .to(VersionTargets::Table, VersionTargets::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_history_episode")
                        .from(ActivityHistory::Table, ActivityHistory::EpisodeId)
                        .to(Episodes::Table, Episodes::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_history_tracked")
                        .from(ActivityHistory::Table, ActivityHistory::TrackedDownloadId)
                        .to(TrackedDownloads::Table, TrackedDownloads::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;
    create_idx(manager, "idx_history_created", ActivityHistory::Table, vec![ActivityHistory::CreatedAt.into_iden()]).await?;
    create_idx(
        manager,
        "idx_history_item_created",
        ActivityHistory::Table,
        vec![ActivityHistory::MediaItemId.into_iden(), ActivityHistory::CreatedAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_history_event_created",
        ActivityHistory::Table,
        vec![ActivityHistory::EventType.into_iden(), ActivityHistory::CreatedAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_history_vt",
        ActivityHistory::Table,
        vec![ActivityHistory::VersionTargetId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_history_ep",
        ActivityHistory::Table,
        vec![ActivityHistory::EpisodeId.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_history_td",
        ActivityHistory::Table,
        vec![ActivityHistory::TrackedDownloadId.into_iden()],
    )
    .await?;

    Ok(())
}

async fn create_integration_and_job_tables(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    // 56. media_servers
    manager
        .create_table(
            Table::create()
                .table(MediaServers::Table)
                .if_not_exists()
                .col(pk_big_id(MediaServers::Id))
                .col(ColumnDef::new(MediaServers::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(MediaServers::ServerType).string_len(16).not_null())
                .col(ColumnDef::new(MediaServers::BaseUrl).string_len(512).not_null())
                .col(ColumnDef::new(MediaServers::ApiTokenEnc).text().null())
                .col(ColumnDef::new(MediaServers::AllowInsecureTls).boolean().not_null().default(false))
                .col(ColumnDef::new(MediaServers::Enabled).boolean().not_null().default(true))
                .col(ColumnDef::new(MediaServers::NotifyOnImport).boolean().not_null().default(true))
                .col(ColumnDef::new(MediaServers::NotifyOnUpgrade).boolean().not_null().default(true))
                .col(ColumnDef::new(MediaServers::NotifyOnRename).boolean().not_null().default(true))
                .col(ColumnDef::new(MediaServers::NotifyOnDelete).boolean().not_null().default(true))
                .col(ColumnDef::new(MediaServers::PathMappingsJson).text().not_null().default("[]"))
                .col(ColumnDef::new(MediaServers::ServerName).string_len(128).null())
                .col(ColumnDef::new(MediaServers::ServerVersion).string_len(64).null())
                .col(ColumnDef::new(MediaServers::LastStatus).string_len(32).null())
                .col(ColumnDef::new(MediaServers::LastError).text().null())
                .col(col_ts_null(MediaServers::LastSyncedAt))
                .col(col_ts(MediaServers::CreatedAt))
                .col(col_ts(MediaServers::UpdatedAt))
                .check(Expr::cust("server_type IN ('plex', 'jellyfin', 'emby')"))
                .to_owned(),
        )
        .await?;

    // 57. notification_channels
    manager
        .create_table(
            Table::create()
                .table(NotificationChannels::Table)
                .if_not_exists()
                .col(pk_big_id(NotificationChannels::Id))
                .col(ColumnDef::new(NotificationChannels::Name).string_len(128).not_null().unique_key())
                .col(ColumnDef::new(NotificationChannels::ChannelType).string_len(32).not_null())
                .col(ColumnDef::new(NotificationChannels::Enabled).boolean().not_null().default(true))
                .col(ColumnDef::new(NotificationChannels::AllowInsecureTls).boolean().not_null().default(false))
                .col(ColumnDef::new(NotificationChannels::OnGrab).boolean().not_null().default(false))
                .col(ColumnDef::new(NotificationChannels::OnImport).boolean().not_null().default(true))
                .col(ColumnDef::new(NotificationChannels::OnUpgrade).boolean().not_null().default(true))
                .col(ColumnDef::new(NotificationChannels::OnRename).boolean().not_null().default(false))
                .col(ColumnDef::new(NotificationChannels::OnDelete).boolean().not_null().default(false))
                .col(ColumnDef::new(NotificationChannels::OnDownloadFailed).boolean().not_null().default(true))
                .col(ColumnDef::new(NotificationChannels::OnHealthIssue).boolean().not_null().default(true))
                .col(ColumnDef::new(NotificationChannels::ConfigJson).text().not_null().default("{}"))
                .col(ColumnDef::new(NotificationChannels::SecretConfigEnc).text().null())
                .col(ColumnDef::new(NotificationChannels::LastStatus).string_len(32).null())
                .col(ColumnDef::new(NotificationChannels::LastError).text().null())
                .col(col_ts_null(NotificationChannels::LastSentAt))
                .col(col_ts(NotificationChannels::CreatedAt))
                .col(col_ts(NotificationChannels::UpdatedAt))
                .check(Expr::cust(
                    "channel_type IN ('discord', 'ntfy', 'gotify', 'pushover', 'telegram', 'webhook')",
                ))
                .to_owned(),
        )
        .await?;

    // 58. job_schedules
    manager
        .create_table(
            Table::create()
                .table(JobSchedules::Table)
                .if_not_exists()
                .col(ColumnDef::new(JobSchedules::TaskKey).string_len(64).not_null().primary_key())
                .col(ColumnDef::new(JobSchedules::Enabled).boolean().not_null().default(true))
                .col(ColumnDef::new(JobSchedules::IntervalSecs).integer().not_null())
                .col(col_ts_null(JobSchedules::LastRunAt))
                .col(col_ts(JobSchedules::NextRunAt))
                .col(ColumnDef::new(JobSchedules::LastStatus).string_len(16).null())
                .col(ColumnDef::new(JobSchedules::LastMessage).text().null())
                .col(ColumnDef::new(JobSchedules::LastDurationMs).big_integer().null())
                .check(Expr::cust("interval_secs > 0"))
                .to_owned(),
        )
        .await?;

    // 59. jobs
    manager
        .create_table(
            Table::create()
                .table(Jobs::Table)
                .if_not_exists()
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
                .check(Expr::cust("max_attempts >= 1"))
                .foreign_key(
                    ForeignKey::create()
                        .name("fk_jobs_created_by_user")
                        .from(Jobs::Table, Jobs::CreatedByUserId)
                        .to(Users::Table, Users::Id)
                        .on_delete(ForeignKeyAction::SetNull),
                )
                .to_owned(),
        )
        .await?;

    // Partial unique index enforcing single active job per dedup_key (SQLite >= 3.8 + PostgreSQL).
    manager
        .get_connection()
        .execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_jobs_active_dedup \
             ON jobs (dedup_key) \
             WHERE dedup_key IS NOT NULL AND state IN ('queued', 'running')",
        )
        .await?;
    create_idx(
        manager,
        "idx_jobs_claim",
        Jobs::Table,
        vec![
            Jobs::State.into_iden(),
            Jobs::QueueClass.into_iden(),
            Jobs::Priority.into_iden(),
            Jobs::RunAfter.into_iden(),
        ],
    )
    .await?;
    create_idx(manager, "idx_jobs_created_at", Jobs::Table, vec![Jobs::CreatedAt.into_iden()]).await?;
    create_idx(
        manager,
        "idx_jobs_lease",
        Jobs::Table,
        vec![Jobs::State.into_iden(), Jobs::LeasedUntil.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_jobs_kind_created",
        Jobs::Table,
        vec![Jobs::Kind.into_iden(), Jobs::CreatedAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_jobs_state_created",
        Jobs::Table,
        vec![Jobs::State.into_iden(), Jobs::CreatedAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_jobs_created_by",
        Jobs::Table,
        vec![Jobs::CreatedByUserId.into_iden()],
    )
    .await?;

    // 60. outbox_events
    manager
        .create_table(
            Table::create()
                .table(OutboxEvents::Table)
                .if_not_exists()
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
                .check(Expr::cust("state IN ('pending', 'processing', 'sent', 'dead')"))
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_outbox_state_next",
        OutboxEvents::Table,
        vec![OutboxEvents::State.into_iden(), OutboxEvents::NextAttemptAt.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_outbox_lease",
        OutboxEvents::Table,
        vec![OutboxEvents::State.into_iden(), OutboxEvents::LeasedUntil.into_iden()],
    )
    .await?;
    create_idx(
        manager,
        "idx_outbox_dedup_state",
        OutboxEvents::Table,
        vec![OutboxEvents::DedupKey.into_iden(), OutboxEvents::State.into_iden()],
    )
    .await?;

    // 61. http_metadata_cache
    manager
        .create_table(
            Table::create()
                .table(HttpMetadataCache::Table)
                .if_not_exists()
                .col(ColumnDef::new(HttpMetadataCache::CacheKey).string_len(255).not_null().primary_key())
                .col(ColumnDef::new(HttpMetadataCache::Etag).string_len(255).null())
                .col(ColumnDef::new(HttpMetadataCache::PayloadJson).text().not_null())
                .col(col_ts(HttpMetadataCache::ExpiresAt))
                .col(col_ts(HttpMetadataCache::UpdatedAt))
                .to_owned(),
        )
        .await?;
    create_idx(
        manager,
        "idx_http_metadata_cache_expires",
        HttpMetadataCache::Table,
        vec![HttpMetadataCache::ExpiresAt.into_iden()],
    )
    .await?;

    Ok(())
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
    Username,
    Email,
    PasswordHash,
    Disabled,
    PreferencesJson,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Roles {
    Table,
    Id,
    Name,
    Description,
    IsSystem,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum RolePermissions {
    Table,
    RoleId,
    Permission,
}

#[derive(DeriveIden)]
enum UserRoles {
    Table,
    UserId,
    RoleId,
    Source,
}

#[derive(DeriveIden)]
enum UserPermissionOverrides {
    Table,
    UserId,
    Permission,
    Effect,
}

#[derive(DeriveIden)]
enum UserIdentities {
    Table,
    Id,
    UserId,
    Provider,
    ProviderSubject,
    MetadataJson,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Sessions {
    Table,
    Id,
    UserId,
    TokenHash,
    UserAgent,
    IpAddress,
    ExpiresAt,
    CreatedAt,
}

#[derive(DeriveIden)]
enum ApiKeys {
    Table,
    Id,
    UserId,
    Name,
    KeyPrefix,
    KeyHash,
    ScopesJson,
    LastUsedAt,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Settings {
    Table,
    Key,
    SchemaVersion,
    ValueText,
    Encrypted,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum AuditLogs {
    Table,
    Id,
    UserId,
    EventType,
    Provider,
    IpAddress,
    UserAgent,
    DetailsJson,
    CreatedAt,
}

#[derive(DeriveIden)]
enum QualityDefinitions {
    Table,
    Id,
    QualityName,
    Title,
    MinMbPerMin,
    MaxMbPerMin,
    PreferredMbPerMin,
}

#[derive(DeriveIden)]
enum QualityProfiles {
    Table,
    Id,
    Name,
    MediaType,
    Mode,
    UpgradeAllowed,
    CutoffQuality,
    MinFormatScore,
    CutoffFormatScore,
    MinUpgradeIncrement,
    SimpleConfigJson,
    Source,
    ExternalId,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum QualityProfileItems {
    Table,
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
enum CustomFormats {
    Table,
    Id,
    Name,
    Description,
    IncludeWhenRenaming,
    ConditionsJson,
    Source,
    ExternalId,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum QualityProfileFormatScores {
    Table,
    QualityProfileId,
    CustomFormatId,
    Score,
}

#[derive(DeriveIden)]
enum ProfileSyncSources {
    Table,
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
enum Libraries {
    Table,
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
enum RootFolders {
    Table,
    Id,
    LibraryId,
    Path,
    IsDefault,
    CreatedAt,
}

#[derive(DeriveIden)]
enum VirtualLibraries {
    Table,
    Id,
    Name,
    MediaType,
    RulesJson,
    Enabled,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum Collections {
    Table,
    Id,
    TmdbId,
    Title,
    Overview,
    PosterUrl,
    BackdropUrl,
    Monitored,
    LibraryId,
    RootFolderId,
    QualityProfileId,
    MinimumAvailability,
    SearchOnAdd,
    LastSyncedAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum CollectionParts {
    Table,
    CollectionId,
    TmdbMovieId,
    Title,
    Year,
    PosterUrl,
    ReleaseDate,
    MediaItemId,
}

#[derive(DeriveIden)]
enum MediaItems {
    Table,
    Id,
    MediaType,
    Title,
    SortTitle,
    Year,
    Overview,
    Status,
    PosterUrl,
    BackdropUrl,
    RuntimeMins,
    ContentRating,
    OriginalLanguage,
    CollectionId,
    LastMetadataSyncAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum MovieDetails {
    Table,
    MediaItemId,
    InCinemasDate,
    DigitalReleaseDate,
    PhysicalReleaseDate,
}

#[derive(DeriveIden)]
enum SeriesDetails {
    Table,
    MediaItemId,
    SeriesType,
    BroadcastType,
    NetworkName,
    EpisodeOrdering,
    TmdbEpisodeGroupId,
}

#[derive(DeriveIden)]
enum MediaExternalIds {
    Table,
    Id,
    MediaItemId,
    Provider,
    ExternalId,
}

#[derive(DeriveIden)]
enum MediaAliases {
    Table,
    Id,
    MediaItemId,
    Alias,
    NormalizedAlias,
    Language,
    Source,
}

#[derive(DeriveIden)]
enum Genres {
    Table,
    Id,
    Name,
}

#[derive(DeriveIden)]
enum MediaItemGenres {
    Table,
    MediaItemId,
    GenreId,
}

#[derive(DeriveIden)]
enum Seasons {
    Table,
    Id,
    MediaItemId,
    SeasonNumber,
    Name,
    Overview,
    PosterUrl,
    AirDate,
}

#[derive(DeriveIden)]
enum Episodes {
    Table,
    Id,
    MediaItemId,
    SeasonId,
    SeasonNumber,
    EpisodeNumber,
    AbsoluteNumber,
    SceneSeasonNumber,
    SceneEpisodeNumber,
    SceneAbsoluteNumber,
    Title,
    Overview,
    AirDate,
    AirTimestamp,
    RuntimeMins,
}

#[derive(DeriveIden)]
enum AnimeIdMappings {
    Table,
    Id,
    AnilistId,
    AnidbId,
    MalId,
    TmdbId,
    TvdbId,
    ImdbId,
    MediaType,
    SeasonTmdb,
    SeasonTvdb,
    Source,
    UpdatedAt,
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
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum VersionTargetEpisodes {
    Table,
    VersionTargetId,
    EpisodeId,
    Monitored,
    HasFile,
    CutoffMet,
}

#[derive(DeriveIden)]
enum MediaFiles {
    Table,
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
enum MediaFileEpisodes {
    Table,
    MediaFileId,
    EpisodeId,
}

#[derive(DeriveIden)]
enum ImportExclusions {
    Table,
    Id,
    MediaType,
    TmdbId,
    Title,
    Year,
    CreatedAt,
}

#[derive(DeriveIden)]
enum Tags {
    Table,
    Id,
    Name,
    CreatedAt,
}

#[derive(Copy, Clone, DeriveIden)]
enum VersionTargetTags {
    Table,
    VersionTargetId,
    TagId,
}

#[derive(Copy, Clone, DeriveIden)]
enum LibraryDefaultTags {
    Table,
    LibraryId,
    TagId,
}

#[derive(DeriveIden)]
enum DownloadClients {
    Table,
    Id,
    Name,
    ClientType,
    Protocol,
    BaseUrl,
    Username,
    SecretEnc,
    CategoryMovies,
    CategoryTv,
    CategoryAnime,
    Priority,
    Enabled,
    RemoveCompleted,
    RemoveFailed,
    AddPaused,
    IgnoreTlsErrors,
    SeedRelocatePath,
    LastError,
    LastCheckedAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum RemotePathMappings {
    Table,
    Id,
    Host,
    RemotePath,
    LocalPath,
    CreatedAt,
    UpdatedAt,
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

#[derive(DeriveIden)]
enum ReleaseProfiles {
    Table,
    Id,
    Name,
    Enabled,
    RequiredJson,
    IgnoredJson,
    IndexerId,
    CreatedAt,
    UpdatedAt,
}

#[derive(Copy, Clone, DeriveIden)]
enum IndexerTags {
    Table,
    IndexerId,
    TagId,
}

#[derive(Copy, Clone, DeriveIden)]
enum DownloadClientTags {
    Table,
    DownloadClientId,
    TagId,
}

#[derive(Copy, Clone, DeriveIden)]
enum DelayProfileTags {
    Table,
    DelayProfileId,
    TagId,
}

#[derive(Copy, Clone, DeriveIden)]
enum ReleaseProfileTags {
    Table,
    ReleaseProfileId,
    TagId,
}

#[derive(DeriveIden)]
enum TrackedDownloads {
    Table,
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

#[derive(DeriveIden)]
enum TrackedDownloadEpisodes {
    Table,
    TrackedDownloadId,
    EpisodeId,
}

#[derive(DeriveIden)]
enum ActiveDownloadClaims {
    Table,
    ClaimKey,
    TrackedDownloadId,
    CreatedAt,
}

#[derive(DeriveIden)]
enum PendingDelayedGrabs {
    Table,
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
}

#[derive(DeriveIden)]
enum PendingDelayedGrabEpisodes {
    Table,
    PendingGrabId,
    EpisodeId,
}

#[derive(DeriveIden)]
enum DownloadBlocklist {
    Table,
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
    Table,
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
enum MediaServers {
    Table,
    Id,
    Name,
    ServerType,
    BaseUrl,
    ApiTokenEnc,
    AllowInsecureTls,
    Enabled,
    NotifyOnImport,
    NotifyOnUpgrade,
    NotifyOnRename,
    NotifyOnDelete,
    PathMappingsJson,
    ServerName,
    ServerVersion,
    LastStatus,
    LastError,
    LastSyncedAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum NotificationChannels {
    Table,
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
    ConfigJson,
    SecretConfigEnc,
    LastStatus,
    LastError,
    LastSentAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum JobSchedules {
    Table,
    TaskKey,
    Enabled,
    IntervalSecs,
    LastRunAt,
    NextRunAt,
    LastStatus,
    LastMessage,
    LastDurationMs,
}

#[derive(DeriveIden)]
enum Jobs {
    Table,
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
    Table,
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
enum HttpMetadataCache {
    Table,
    CacheKey,
    Etag,
    PayloadJson,
    ExpiresAt,
    UpdatedAt,
}
