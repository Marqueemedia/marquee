//! Migration 0019: Sidecar-owned watchlist tables, invite target Plex columns, and
//! `watchlist.settings` separation.
//!
//! Moves non-login MDBList credentials out of Core `user_identities` into sidecar-owned
//! `user_watchlist_links`, moves Plex auto-request preferences out of `user_request_quotas`
//! into `user_watchlist_preferences`, promotes `invite.target_plex.{id}` out of global
//! `settings` into typed columns on `user_invites`, and separates `watchlist.settings` from
//! `requests.settings`. Both `up` and `down` work identically on SQLite and PostgreSQL.

use chrono::{DateTime, FixedOffset, Utc};
use sea_orm_migration::prelude::*;
use serde_json::{Map, Value};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[derive(DeriveIden)]
enum Users {
    Table,
    Id,
}

#[derive(DeriveIden)]
enum UserIdentities {
    Table,
    UserId,
    Provider,
    ProviderIssuer,
    ProviderSubject,
    MetadataJson,
    AccessTokenEnc,
    TokenUpdatedAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserWatchlistLinks {
    Table,
    Id,
    UserId,
    Provider,
    ExternalSubject,
    ExternalUsername,
    ApiKeyEnc,
    AutoRequestEnabled,
    TokenStale,
    MetadataJson,
    TokenUpdatedAt,
    LastSyncedAt,
    CreatedAt,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserWatchlistPreferences {
    Table,
    UserId,
    PlexAutoRequestMovies,
    PlexAutoRequestTv,
    UpdatedAt,
}

#[derive(DeriveIden)]
enum UserRequestQuotas {
    Table,
    PlexAutoRequestMovies,
    PlexAutoRequestTv,
}

#[derive(DeriveIden)]
enum UserInvites {
    Table,
    Id,
    TargetPlexId,
    TargetPlexUsername,
    TargetPlexEmail,
}

#[derive(DeriveIden)]
enum Settings {
    Table,
    Key,
    ValueText,
    SchemaVersion,
    Encrypted,
    UpdatedAt,
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();

        // 1. Create sidecar-owned `user_watchlist_links` and migrate MDBList rows out of Core
        //    `user_identities` so non-login API keys can never affect login/lockout protection.
        manager
            .create_table(
                Table::create()
                    .table(UserWatchlistLinks::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserWatchlistLinks::Id)
                            .big_integer()
                            .not_null()
                            .auto_increment()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::UserId)
                            .char_len(36)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::Provider)
                            .string_len(32)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::ExternalSubject)
                            .string_len(255)
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::ExternalUsername)
                            .string_len(128)
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::ApiKeyEnc)
                            .text()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::AutoRequestEnabled)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::TokenStale)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::MetadataJson)
                            .text()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::TokenUpdatedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::LastSyncedAt)
                            .timestamp_with_time_zone()
                            .null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::CreatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistLinks::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .check(Expr::col(UserWatchlistLinks::Provider).is_in(["mdblist"]))
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_watchlist_links_user")
                            .from(UserWatchlistLinks::Table, UserWatchlistLinks::UserId)
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_watchlist_links_user_provider \
             ON user_watchlist_links (user_id, provider)",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_user_watchlist_links_provider_subject \
             ON user_watchlist_links (provider, external_subject)",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_user_watchlist_links_provider \
             ON user_watchlist_links (provider)",
        )
        .await?;

        // Backfill any existing MDBList rows from `user_identities` into `user_watchlist_links`.
        // MDBList encryption AAD is keyed by `user_id` (not `user_identities.id`), so `access_token_enc`
        // migrates verbatim without requiring SecretKey access during schema migration.
        let select_mdblist = Query::select()
            .columns([
                UserIdentities::UserId,
                UserIdentities::Provider,
                UserIdentities::ProviderSubject,
                UserIdentities::MetadataJson,
                UserIdentities::AccessTokenEnc,
                UserIdentities::TokenUpdatedAt,
                UserIdentities::CreatedAt,
                UserIdentities::UpdatedAt,
            ])
            .from(UserIdentities::Table)
            .and_where(Expr::col(UserIdentities::Provider).eq("mdblist"))
            .to_owned();
        let mdblist_rows = conn.query_all(&select_mdblist).await?;
        for row in mdblist_rows {
            let user_id: String = row.try_get("", "user_id")?;
            let provider: String = row.try_get("", "provider")?;
            let subject: String = row.try_get("", "provider_subject")?;
            let metadata_json: Option<String> = row.try_get("", "metadata_json")?;
            let api_key_enc: Option<String> = row.try_get("", "access_token_enc")?;
            let Some(api_key_enc) = api_key_enc.filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let token_updated_at: Option<DateTime<FixedOffset>> =
                row.try_get("", "token_updated_at")?;
            let created_at: DateTime<FixedOffset> = row.try_get("", "created_at")?;
            let updated_at: DateTime<FixedOffset> = row.try_get("", "updated_at")?;

            let parsed_meta = metadata_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            let external_username = parsed_meta
                .as_ref()
                .and_then(|v| v.get("username"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let auto_request_enabled = parsed_meta
                .as_ref()
                .and_then(|v| v.get("auto_request_enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let token_stale = parsed_meta
                .as_ref()
                .and_then(|v| v.get("token_stale"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let last_synced_at = parsed_meta
                .as_ref()
                .and_then(|v| v.get("last_synced_at"))
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok());

            let insert = Query::insert()
                .into_table(UserWatchlistLinks::Table)
                .columns([
                    UserWatchlistLinks::UserId,
                    UserWatchlistLinks::Provider,
                    UserWatchlistLinks::ExternalSubject,
                    UserWatchlistLinks::ExternalUsername,
                    UserWatchlistLinks::ApiKeyEnc,
                    UserWatchlistLinks::AutoRequestEnabled,
                    UserWatchlistLinks::TokenStale,
                    UserWatchlistLinks::MetadataJson,
                    UserWatchlistLinks::TokenUpdatedAt,
                    UserWatchlistLinks::LastSyncedAt,
                    UserWatchlistLinks::CreatedAt,
                    UserWatchlistLinks::UpdatedAt,
                ])
                .values_panic([
                    user_id.into(),
                    provider.into(),
                    subject.into(),
                    external_username.into(),
                    api_key_enc.into(),
                    auto_request_enabled.into(),
                    token_stale.into(),
                    metadata_json.into(),
                    token_updated_at.into(),
                    last_synced_at.into(),
                    created_at.into(),
                    updated_at.into(),
                ])
                .on_conflict(
                    OnConflict::columns([UserWatchlistLinks::UserId, UserWatchlistLinks::Provider])
                        .do_nothing()
                        .to_owned(),
                )
                .to_owned();
            manager.exec_stmt(insert).await?;
        }
        let delete_mdblist_identities = Query::delete()
            .from_table(UserIdentities::Table)
            .and_where(Expr::col(UserIdentities::Provider).eq("mdblist"))
            .to_owned();
        manager.exec_stmt(delete_mdblist_identities).await?;

        // 2. Create sidecar-owned `user_watchlist_preferences` and migrate Plex auto-request
        //    flags out of `user_request_quotas`.
        manager
            .create_table(
                Table::create()
                    .table(UserWatchlistPreferences::Table)
                    .if_not_exists()
                    .col(
                        ColumnDef::new(UserWatchlistPreferences::UserId)
                            .char_len(36)
                            .not_null()
                            .primary_key(),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistPreferences::PlexAutoRequestMovies)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistPreferences::PlexAutoRequestTv)
                            .boolean()
                            .not_null()
                            .default(false),
                    )
                    .col(
                        ColumnDef::new(UserWatchlistPreferences::UpdatedAt)
                            .timestamp_with_time_zone()
                            .not_null(),
                    )
                    .foreign_key(
                        ForeignKey::create()
                            .name("fk_user_watchlist_preferences_user")
                            .from(
                                UserWatchlistPreferences::Table,
                                UserWatchlistPreferences::UserId,
                            )
                            .to(Users::Table, Users::Id)
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .to_owned(),
            )
            .await?;

        if manager
            .has_column("user_request_quotas", "plex_auto_request_movies")
            .await?
        {
            conn.execute_unprepared(
                "INSERT INTO user_watchlist_preferences \
                 (user_id, plex_auto_request_movies, plex_auto_request_tv, updated_at) \
                 SELECT user_id, plex_auto_request_movies, plex_auto_request_tv, updated_at \
                 FROM user_request_quotas \
                 WHERE plex_auto_request_movies = TRUE OR plex_auto_request_tv = TRUE \
                 ON CONFLICT (user_id) DO NOTHING",
            )
            .await?;

            // Remove quota rows that only existed to carry auto-request toggles.
            conn.execute_unprepared(
                "DELETE FROM user_request_quotas \
                 WHERE movie_limit IS NULL \
                   AND movie_window_days IS NULL \
                   AND tv_limit IS NULL \
                   AND tv_window_days IS NULL",
            )
            .await?;

            manager
                .alter_table(
                    Table::alter()
                        .table(UserRequestQuotas::Table)
                        .drop_column(UserRequestQuotas::PlexAutoRequestMovies)
                        .to_owned(),
                )
                .await?;
        }
        if manager
            .has_column("user_request_quotas", "plex_auto_request_tv")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserRequestQuotas::Table)
                        .drop_column(UserRequestQuotas::PlexAutoRequestTv)
                        .to_owned(),
                )
                .await?;
        }

        // 3. Separate `watchlist.settings` (`plex_watchlist_sync_*`) out of `requests.settings`.
        let select_req_settings = Query::select()
            .columns([Settings::Key, Settings::ValueText])
            .from(Settings::Table)
            .and_where(Expr::col(Settings::Key).is_in(["requests.settings", "watchlist.settings"]))
            .to_owned();
        let setting_rows = conn.query_all(&select_req_settings).await?;
        let mut requests_json: Option<String> = None;
        let mut has_watchlist_settings = false;
        for row in setting_rows {
            let key: String = row.try_get("", "key")?;
            let val: String = row.try_get("", "value_text")?;
            if key == "requests.settings" {
                requests_json = Some(val);
            } else if key == "watchlist.settings" {
                has_watchlist_settings = true;
            }
        }
        if let Some(raw_req) = requests_json
            && let Ok(mut obj) = serde_json::from_str::<Map<String, Value>>(&raw_req)
        {
            let enabled = obj
                .remove("plex_watchlist_sync_enabled")
                .and_then(|v| v.as_bool());
            let interval = obj
                .remove("plex_watchlist_sync_interval_secs")
                .and_then(|v| v.as_i64());
            if enabled.is_some() || interval.is_some() {
                let now = Utc::now().fixed_offset();
                if !has_watchlist_settings {
                    let wl_json = serde_json::json!({
                        "plex_watchlist_sync_enabled": enabled.unwrap_or(false),
                        "plex_watchlist_sync_interval_secs": interval.unwrap_or(1800).clamp(300, 86_400),
                    })
                    .to_string();
                    let insert_wl = Query::insert()
                        .into_table(Settings::Table)
                        .columns([
                            Settings::Key,
                            Settings::ValueText,
                            Settings::SchemaVersion,
                            Settings::Encrypted,
                            Settings::UpdatedAt,
                        ])
                        .values_panic([
                            "watchlist.settings".into(),
                            wl_json.into(),
                            1i32.into(),
                            false.into(),
                            now.into(),
                        ])
                        .on_conflict(
                            OnConflict::column(Settings::Key).do_nothing().to_owned(),
                        )
                        .to_owned();
                    manager.exec_stmt(insert_wl).await?;
                }
                let cleaned_req = Value::Object(obj).to_string();
                let update_req = Query::update()
                    .table(Settings::Table)
                    .value(Settings::ValueText, cleaned_req)
                    .value(Settings::UpdatedAt, now)
                    .and_where(Expr::col(Settings::Key).eq("requests.settings"))
                    .to_owned();
                manager.exec_stmt(update_req).await?;
            }
        }

        // 4. Promote `invite.target_plex.{id}` out of global `settings` into nullable columns on
        //    `user_invites` (fixes backup/restore failures and automatic role-delete cleanup).
        if !manager.has_column("user_invites", "target_plex_id").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .add_column(ColumnDef::new(UserInvites::TargetPlexId).string_len(128).null())
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("user_invites", "target_plex_username")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .add_column(
                            ColumnDef::new(UserInvites::TargetPlexUsername)
                                .string_len(128)
                                .null(),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("user_invites", "target_plex_email")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .add_column(
                            ColumnDef::new(UserInvites::TargetPlexEmail)
                                .string_len(255)
                                .null(),
                        )
                        .to_owned(),
                )
                .await?;
        }

        let select_invite_targets = Query::select()
            .columns([Settings::Key, Settings::ValueText])
            .from(Settings::Table)
            .and_where(Expr::col(Settings::Key).like("invite.target%"))
            .to_owned();
        let target_rows = conn.query_all(&select_invite_targets).await?;
        let mut keys_to_delete: Vec<String> = Vec::new();
        for row in target_rows {
            let key: String = row.try_get("", "key")?;
            let Some(id_str) = key.strip_prefix("invite.target_plex.") else {
                continue;
            };
            keys_to_delete.push(key.clone());
            let Ok(invite_id) = id_str.parse::<i64>() else {
                continue;
            };
            let value_text: String = row.try_get("", "value_text")?;
            if let Ok(parsed) = serde_json::from_str::<Value>(&value_text)
                && let Some(plex_id) = parsed
                    .get("plex_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            {
                let username = parsed
                    .get("username")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let email = parsed
                    .get("email")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let upd = Query::update()
                    .table(UserInvites::Table)
                    .value(UserInvites::TargetPlexId, Some(plex_id.to_string()))
                    .value(UserInvites::TargetPlexUsername, username)
                    .value(UserInvites::TargetPlexEmail, email)
                    .and_where(Expr::col(UserInvites::Id).eq(invite_id))
                    .to_owned();
                manager.exec_stmt(upd).await?;
            }
        }
        if !keys_to_delete.is_empty() {
            let del = Query::delete()
                .from_table(Settings::Table)
                .and_where(Expr::col(Settings::Key).is_in(keys_to_delete))
                .to_owned();
            manager.exec_stmt(del).await?;
        }

        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        let now = Utc::now().fixed_offset();

        // 1. Reverse-migrate `user_invites.target_plex_*` back to `settings` (`invite.target_plex.<id>`)
        //    before dropping the columns so rollbacks are lossless.
        if manager.has_column("user_invites", "target_plex_id").await? {
            let select_targets = Query::select()
                .columns([
                    UserInvites::Id,
                    UserInvites::TargetPlexId,
                    UserInvites::TargetPlexUsername,
                    UserInvites::TargetPlexEmail,
                ])
                .from(UserInvites::Table)
                .and_where(Expr::col(UserInvites::TargetPlexId).is_not_null())
                .to_owned();
            let rows = conn.query_all(&select_targets).await?;
            for row in rows {
                let id: i64 = row.try_get("", "id")?;
                let Some(plex_id) = row.try_get::<Option<String>>("", "target_plex_id")? else {
                    continue;
                };
                if plex_id.trim().is_empty() {
                    continue;
                }
                let username: Option<String> = row.try_get("", "target_plex_username")?;
                let email: Option<String> = row.try_get("", "target_plex_email")?;
                let payload = serde_json::json!({
                    "plex_id": plex_id,
                    "username": username,
                    "email": email,
                })
                .to_string();
                let key = format!("invite.target_plex.{id}");
                let ins = Query::insert()
                    .into_table(Settings::Table)
                    .columns([
                        Settings::Key,
                        Settings::ValueText,
                        Settings::SchemaVersion,
                        Settings::Encrypted,
                        Settings::UpdatedAt,
                    ])
                    .values_panic([
                        key.into(),
                        payload.into(),
                        1i32.into(),
                        false.into(),
                        now.into(),
                    ])
                    .on_conflict(
                        OnConflict::column(Settings::Key)
                            .update_columns([Settings::ValueText, Settings::UpdatedAt])
                            .to_owned(),
                    )
                    .to_owned();
                manager.exec_stmt(ins).await?;
            }
        }

        if manager
            .has_column("user_invites", "target_plex_email")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .drop_column(UserInvites::TargetPlexEmail)
                        .to_owned(),
                )
                .await?;
        }
        if manager
            .has_column("user_invites", "target_plex_username")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .drop_column(UserInvites::TargetPlexUsername)
                        .to_owned(),
                )
                .await?;
        }
        if manager.has_column("user_invites", "target_plex_id").await? {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserInvites::Table)
                        .drop_column(UserInvites::TargetPlexId)
                        .to_owned(),
                )
                .await?;
        }

        // 2. Merge `watchlist.settings` back into `requests.settings` and remove `watchlist.settings`.
        let select_settings = Query::select()
            .columns([Settings::Key, Settings::ValueText])
            .from(Settings::Table)
            .and_where(Expr::col(Settings::Key).is_in(["requests.settings", "watchlist.settings"]))
            .to_owned();
        let s_rows = conn.query_all(&select_settings).await?;
        let mut req_val: Option<String> = None;
        let mut wl_val: Option<String> = None;
        for row in s_rows {
            let key: String = row.try_get("", "key")?;
            let val: String = row.try_get("", "value_text")?;
            if key == "requests.settings" {
                req_val = Some(val);
            } else if key == "watchlist.settings" {
                wl_val = Some(val);
            }
        }
        if let Some(wl_raw) = wl_val {
            if let Ok(wl_obj) = serde_json::from_str::<Map<String, Value>>(&wl_raw) {
                let mut merged = req_val
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok())
                    .unwrap_or_default();
                if let Some(enabled) = wl_obj.get("plex_watchlist_sync_enabled") {
                    merged.insert("plex_watchlist_sync_enabled".to_string(), enabled.clone());
                }
                if let Some(interval) = wl_obj.get("plex_watchlist_sync_interval_secs") {
                    merged.insert(
                        "plex_watchlist_sync_interval_secs".to_string(),
                        interval.clone(),
                    );
                }
                let merged_str = Value::Object(merged).to_string();
                let upsert_req = Query::insert()
                    .into_table(Settings::Table)
                    .columns([
                        Settings::Key,
                        Settings::ValueText,
                        Settings::SchemaVersion,
                        Settings::Encrypted,
                        Settings::UpdatedAt,
                    ])
                    .values_panic([
                        "requests.settings".into(),
                        merged_str.into(),
                        1i32.into(),
                        false.into(),
                        now.into(),
                    ])
                    .on_conflict(
                        OnConflict::column(Settings::Key)
                            .update_columns([Settings::ValueText, Settings::UpdatedAt])
                            .to_owned(),
                    )
                    .to_owned();
                manager.exec_stmt(upsert_req).await?;
            }
            let del_wl = Query::delete()
                .from_table(Settings::Table)
                .and_where(Expr::col(Settings::Key).eq("watchlist.settings"))
                .to_owned();
            manager.exec_stmt(del_wl).await?;
        }

        // 3. Restore `plex_auto_request_*` columns on `user_request_quotas` and backfill from
        //    `user_watchlist_preferences` before dropping `user_watchlist_preferences`.
        if !manager
            .has_column("user_request_quotas", "plex_auto_request_movies")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserRequestQuotas::Table)
                        .add_column(
                            ColumnDef::new(UserRequestQuotas::PlexAutoRequestMovies)
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }
        if !manager
            .has_column("user_request_quotas", "plex_auto_request_tv")
            .await?
        {
            manager
                .alter_table(
                    Table::alter()
                        .table(UserRequestQuotas::Table)
                        .add_column(
                            ColumnDef::new(UserRequestQuotas::PlexAutoRequestTv)
                                .boolean()
                                .not_null()
                                .default(false),
                        )
                        .to_owned(),
                )
                .await?;
        }

        if manager.has_table("user_watchlist_preferences").await? {
            // `WHERE TRUE` disambiguates `ON CONFLICT` from a `JOIN ... ON` clause in SQLite.
            conn.execute_unprepared(
                "INSERT INTO user_request_quotas \
                 (user_id, plex_auto_request_movies, plex_auto_request_tv, updated_at) \
                 SELECT user_id, plex_auto_request_movies, plex_auto_request_tv, updated_at \
                 FROM user_watchlist_preferences \
                 WHERE TRUE \
                 ON CONFLICT (user_id) DO UPDATE SET \
                   plex_auto_request_movies = excluded.plex_auto_request_movies, \
                   plex_auto_request_tv = excluded.plex_auto_request_tv, \
                   updated_at = excluded.updated_at",
            )
            .await?;
        }

        manager
            .drop_table(
                Table::drop()
                    .table(UserWatchlistPreferences::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;

        // 4. Reverse-migrate `user_watchlist_links` (`provider = 'mdblist'`) back into
        //    `user_identities` before dropping `user_watchlist_links`.
        if manager.has_table("user_watchlist_links").await? {
            let select_links = Query::select()
                .columns([
                    UserWatchlistLinks::UserId,
                    UserWatchlistLinks::Provider,
                    UserWatchlistLinks::ExternalSubject,
                    UserWatchlistLinks::ExternalUsername,
                    UserWatchlistLinks::ApiKeyEnc,
                    UserWatchlistLinks::AutoRequestEnabled,
                    UserWatchlistLinks::TokenStale,
                    UserWatchlistLinks::MetadataJson,
                    UserWatchlistLinks::TokenUpdatedAt,
                    UserWatchlistLinks::CreatedAt,
                    UserWatchlistLinks::UpdatedAt,
                ])
                .from(UserWatchlistLinks::Table)
                .and_where(Expr::col(UserWatchlistLinks::Provider).eq("mdblist"))
                .to_owned();
            let link_rows = conn.query_all(&select_links).await?;
            for row in link_rows {
                let user_id: String = row.try_get("", "user_id")?;
                let provider: String = row.try_get("", "provider")?;
                let subject: String = row.try_get("", "external_subject")?;
                let username: Option<String> = row.try_get("", "external_username")?;
                let api_key_enc: String = row.try_get("", "api_key_enc")?;
                let auto_req: bool = row.try_get("", "auto_request_enabled")?;
                let token_stale: bool = row.try_get("", "token_stale")?;
                let existing_meta: Option<String> = row.try_get("", "metadata_json")?;
                let token_updated_at: Option<DateTime<FixedOffset>> =
                    row.try_get("", "token_updated_at")?;
                let created_at: DateTime<FixedOffset> = row.try_get("", "created_at")?;
                let updated_at: DateTime<FixedOffset> = row.try_get("", "updated_at")?;

                let mut meta = existing_meta
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Map<String, Value>>(s).ok())
                    .unwrap_or_default();
                if let Some(uname) = username {
                    meta.insert("username".to_string(), Value::String(uname));
                }
                meta.insert(
                    "auto_request_enabled".to_string(),
                    Value::Bool(auto_req),
                );
                if token_stale {
                    meta.insert("token_stale".to_string(), Value::Bool(true));
                }
                let meta_str = Some(Value::Object(meta).to_string());

                let ins = Query::insert()
                    .into_table(UserIdentities::Table)
                    .columns([
                        UserIdentities::UserId,
                        UserIdentities::Provider,
                        UserIdentities::ProviderIssuer,
                        UserIdentities::ProviderSubject,
                        UserIdentities::MetadataJson,
                        UserIdentities::AccessTokenEnc,
                        UserIdentities::TokenUpdatedAt,
                        UserIdentities::CreatedAt,
                        UserIdentities::UpdatedAt,
                    ])
                    .values_panic([
                        user_id.into(),
                        provider.into(),
                        "".into(),
                        subject.into(),
                        meta_str.into(),
                        Some(api_key_enc).into(),
                        token_updated_at.into(),
                        created_at.into(),
                        updated_at.into(),
                    ])
                    .on_conflict(
                        OnConflict::columns([
                            UserIdentities::Provider,
                            UserIdentities::ProviderIssuer,
                            UserIdentities::ProviderSubject,
                        ])
                        .do_nothing()
                        .to_owned(),
                    )
                    .to_owned();
                manager.exec_stmt(ins).await?;
            }
        }

        conn.execute_unprepared("DROP INDEX IF EXISTS idx_user_watchlist_links_provider")
            .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_watchlist_links_provider_subject")
            .await?;
        conn.execute_unprepared("DROP INDEX IF EXISTS uq_user_watchlist_links_user_provider")
            .await?;
        manager
            .drop_table(
                Table::drop()
                    .table(UserWatchlistLinks::Table)
                    .if_exists()
                    .to_owned(),
            )
            .await?;

        Ok(())
    }
}
