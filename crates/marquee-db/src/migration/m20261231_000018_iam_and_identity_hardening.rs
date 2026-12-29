//! Migration 0018: IAM uniqueness, issuer-scoped identities, session provenance,
//! per-user calendar feed tokens, and SQLite index parity repair.
//!
//! Owns schema changes required for Step 1 of the Zero-Escape RBAC & Wholly-Owned IAM
//! refactor, with identical `up` and `down` behavior on SQLite and PostgreSQL.

use sea_orm::DatabaseBackend;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Settings {
    Table,
    Key,
    ValueText,
}

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum UserIdentities {
    Table,
    Provider,
    ProviderIssuer,
}

#[derive(DeriveIden)]
enum Sessions {
    Table,
    AuthProvider,
    AuthSubject,
}

#[derive(DeriveIden)]
enum UserCalendarTokens {
    Table,
    UserId,
    TokenHash,
    TokenEnc,
    CreatedAt,
    UpdatedAt,
}

fn normalize_origin_or_issuer(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let backend = manager.get_database_backend();

        // 1. Canonicalize existing email casing and enforce case-insensitive uniqueness on
        //    users(username), users(email) WHERE email IS NOT NULL, and roles(name).
        conn.execute_unprepared(
            "UPDATE users \
             SET email = LOWER(email) \
             WHERE email IS NOT NULL AND email <> LOWER(email)",
        )
        .await?;

        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_users_username_lower \
             ON users (LOWER(username))",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_users_email_lower \
             ON users (LOWER(email)) WHERE email IS NOT NULL",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_roles_name_lower \
             ON roles (LOWER(name))",
        )
        .await?;

        // 2. Scope user_identities by provider_issuer (OIDC issuer URL / Jellyfin server origin)
        //    and enforce one linked identity per (user_id, provider, provider_issuer).
        if !manager
            .has_column("user_identities", "provider_issuer")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .add_column(
                            ColumnDef::new(UserIdentities::ProviderIssuer)
                                .string_len(512)
                                .not_null()
                                .default(""),
                        )
                        .to_owned(),
                )
                .await?;
        }

        // Backfill provider_issuer for existing OIDC/Jellyfin identities from saved auth settings
        // so existing deployments upgrade without breaking active federated logins.
        let select_auth = Query::select()
            .column(Settings::ValueText)
            .from(Settings::Table)
            .and_where(Expr::col(Settings::Key).eq("settings.auth"))
            .to_owned();
        if let Some(row) = conn.query_one(&select_auth).await?
            && let Ok(raw_json) = row.try_get::<String>("", "value_text")
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw_json)
        {
            if let Some(issuer) = val
                .pointer("/oidc/issuer_url")
                .and_then(|v| v.as_str())
                .map(normalize_origin_or_issuer)
                .filter(|s| !s.is_empty())
            {
                let stmt = Query::update()
                    .table(UserIdentities::Table)
                    .value(UserIdentities::ProviderIssuer, issuer)
                    .and_where(Expr::col(UserIdentities::Provider).eq("oidc"))
                    .and_where(Expr::col(UserIdentities::ProviderIssuer).eq(""))
                    .to_owned();
                manager.exec_stmt(stmt).await?;
            }
            if let Some(server_url) = val
                .pointer("/jellyfin/server_url")
                .and_then(|v| v.as_str())
                .map(normalize_origin_or_issuer)
                .filter(|s| !s.is_empty())
            {
                let stmt = Query::update()
                    .table(UserIdentities::Table)
                    .value(UserIdentities::ProviderIssuer, server_url)
                    .and_where(Expr::col(UserIdentities::Provider).eq("jellyfin"))
                    .and_where(Expr::col(UserIdentities::ProviderIssuer).eq(""))
                    .to_owned();
                manager.exec_stmt(stmt).await?;
            }
        }

        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_identities_provider_subject")
            .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_identities_provider_issuer_subject \
             ON user_identities (provider, provider_issuer, provider_subject)",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_identities_user_provider_issuer \
             ON user_identities (user_id, provider, provider_issuer)",
        )
        .await?;

        // 3. Record authentication provenance on sessions so Forward-Auth sessions can be
        //    continuously re-verified against live trusted-proxy headers.
        if !manager.has_column("sessions", "auth_provider").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Sessions::Table)
                        .add_column(ColumnDef::new(Sessions::AuthProvider).string_len(32).null())
                        .to_owned(),
                )
                .await?;
        }
        if !manager.has_column("sessions", "auth_subject").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Sessions::Table)
                        .add_column(ColumnDef::new(Sessions::AuthSubject).string_len(255).null())
                        .to_owned(),
                )
                .await?;
        }

        // 4. Per-user revocable calendar iCal feed tokens (replaces global shared token).
        manager
            .create_table(
                Table::create()
                    .table(UserCalendarTokens::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserCalendarTokens::UserId)
                            .char_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserCalendarTokens::TokenHash)
                            .string_len(64)
                            .not_null(),
                    )
                    .col(ColumnDef::new(UserCalendarTokens::TokenEnc).text().not_null())
                    .col(
                        ColumnDef::new(UserCalendarTokens::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserCalendarTokens::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_calendar_tokens_user")
                            .from(UserCalendarTokens::Table, UserCalendarTokens::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_calendar_tokens_hash \
             ON user_calendar_tokens (token_hash)",
        )
        .await?;

        // 5. Repair SQLite parity drift from m0016 rebuild where idx_media_requests_target was
        //    omitted on SQLite while preserved on PostgreSQL.
        let _ = backend;
        if backend == DatabaseBackend::Sqlite || backend == DatabaseBackend::Postgres {
            conn.execute_unprepared(
                "CREATE INDEX IF NOT EXISTS idx_media_requests_target \
                 ON media_requests (version_target_id)",
            )
            .await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();

        // Deduplicate multi-issuer `(provider, provider_subject)` collisions BEFORE restoring the
        // legacy unique index and before dropping other m0018 schema objects.
        conn.execute_unprepared(
            "DELETE FROM user_identities \
             WHERE id NOT IN ( \
               SELECT MAX(id) FROM user_identities GROUP BY provider, provider_subject \
             )",
        )
        .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_identities_user_provider_issuer")
            .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_identities_provider_issuer_subject")
            .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_identities_provider_subject \
             ON user_identities (provider, provider_subject)",
        )
        .await?;
        if manager
            .has_column("user_identities", "provider_issuer")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserIdentities::Table)
                        .drop_column(UserIdentities::ProviderIssuer)
                        .to_owned(),
                )
                .await?;
        }

        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_calendar_tokens_hash")
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(UserCalendarTokens::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;

        if manager.has_column("sessions", "auth_subject").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Sessions::Table)
                        .drop_column(Sessions::AuthSubject)
                        .to_owned(),
                )
                .await?;
        }
        if manager.has_column("sessions", "auth_provider").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(Sessions::Table)
                        .drop_column(Sessions::AuthProvider)
                        .to_owned(),
                )
                .await?;
        }

        conn.execute_unprepared("DROP INDEX IF EXISTS uq_roles_name_lower")
            .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_users_email_lower")
            .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_users_username_lower")
            .await?;

        Ok(())
    }
}
