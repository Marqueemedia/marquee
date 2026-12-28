//! Personal per-user Import Lists CRUD and shared server list Show/Hide preferences.
//!
//! Owns `list_account_lists`, `get_personal`, `create_personal`, `update_personal`,
//! `delete_personal`, and `set_shared_list_visibility`. One-time legacy migration lives in
//! `personal::legacy_migration`. Does *not* own global admin CRUD (`service.rs`) or IAM (`iam/`).
//! Invariants: rejects `CustomJson`/`CustomRss` and `AddToLibrary`, advisory-locks the 15-list
//! cap on PG, locks rows on update, and verifies live-DB permissions inside `write_tx`.

mod legacy_migration;

use std::collections::HashMap;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{import_lists, user_import_list_preferences};
use marquee_db::{PgLockExt, acquire_tx_advisory_locks};
use marquee_domain::{ImportListAction, ImportListId, ImportListProviderType};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
    sea_query::OnConflict,
};
use secrecy::ExposeSecret;
use secrecy::zeroize::Zeroizing;

use super::ImportListService;
use super::settings::{
    CONFIG_KEY_IMPORT_LISTS_SETTINGS, ImportListsSettings, MAX_MAX_PERSONAL_LISTS_PER_USER,
    MIN_MAX_PERSONAL_LISTS_PER_USER,
};
use super::types::{
    AccountListsOverview, CreatePersonalImportListInput, ImportListView,
    SharedImportListPreferenceView, UpdatePersonalImportListInput, model_to_view,
};
use super::validation::{
    ensure_saved_secret_reuse_safe, import_list_secret_aad, validate_common_fields,
    validate_oauth_handle, validate_provider_config, validate_provider_secret,
};
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::config_store::ConfigStore;
use crate::error::CoreError;
use crate::hooks::UserPrivilegeGuard;
use crate::iam::{IamService, resolve_actor_context_tx};
use crate::requests::RequestUserPrivilegeGuard;

pub(super) const PERSONAL_MAX_ITEMS_PER_SYNC: i32 = 100;
pub(super) const PERSONAL_MIN_SYNC_INTERVAL_MINUTES: i32 = 60;

pub(super) fn reject_personal_arbitrary_feed(
    provider: ImportListProviderType,
) -> Result<(), CoreError> {
    if matches!(
        provider,
        ImportListProviderType::CustomJson | ImportListProviderType::CustomRss
    ) {
        return Err(CoreError::validation(
            "Custom JSON and Custom RSS feeds are restricted to admin-managed global import lists",
            Some("provider"),
        ));
    }
    Ok(())
}

impl ImportListService {
    /// Returns the caller's personal lists and visible shared global server lists along with
    /// the caller's current per-list `hidden` preference.
    pub async fn list_account_lists(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<AccountListsOverview, CoreError> {
        let settings = self.get_settings().await?;
        let max_personal_lists = settings
            .max_personal_lists_per_user
            .clamp(MIN_MAX_PERSONAL_LISTS_PER_USER, MAX_MAX_PERSONAL_LISTS_PER_USER);
        let personal_lists_enabled = actor.has_permission("lists.personal");
        let can_view_shared = actor.is_effective_admin()
            || actor.has_permission("library.view")
            || actor.has_permission("requests.create");
        let conn = self.db.read().conn();
        let uid = actor.user_id.to_string();

        let personal_rows = import_lists::Entity::find()
            .filter(import_lists::Column::OwnerUserId.eq(&uid))
            .order_by_asc(import_lists::Column::DiscoverSortOrder)
            .order_by_asc(import_lists::Column::Name)
            .all(conn)
            .await?;
        let mut lists = Vec::with_capacity(personal_rows.len());
        for row in personal_rows {
            lists.push(model_to_view(row, Vec::new())?);
        }

        let shared_lists = if can_view_shared {
            let mut global_query = import_lists::Entity::find()
                .filter(import_lists::Column::OwnerUserId.is_null())
                .filter(import_lists::Column::Enabled.eq(true))
                .filter(import_lists::Column::ShowOnDiscover.eq(true));
            if !actor.is_effective_admin() {
                global_query = global_query.filter(import_lists::Column::SharedWithUsers.eq(true));
            }
            let global_rows = global_query
                .order_by_asc(import_lists::Column::DiscoverSortOrder)
                .order_by_asc(import_lists::Column::Name)
                .all(conn)
                .await?;

            let hidden_by_list: HashMap<i64, bool> = user_import_list_preferences::Entity::find()
                .filter(user_import_list_preferences::Column::UserId.eq(&uid))
                .all(conn)
                .await?
                .into_iter()
                .map(|p| (p.import_list_id, p.hidden))
                .collect();

            let mut out = Vec::with_capacity(global_rows.len());
            for row in global_rows {
                let Ok(provider) = ImportListProviderType::from_str(&row.provider) else {
                    continue;
                };
                out.push(SharedImportListPreferenceView {
                    id: ImportListId::new(row.id),
                    name: row.name,
                    provider,
                    item_count: row.last_item_count,
                    last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
                    hidden: hidden_by_list.get(&row.id).copied().unwrap_or(false),
                    shared_with_users: row.shared_with_users,
                });
            }
            out
        } else {
            Vec::new()
        };

        Ok(AccountListsOverview {
            personal_lists_enabled,
            max_personal_lists,
            lists,
            shared_lists,
        })
    }

    /// Fetches a single personal import list strictly owned by `actor.user_id`.
    pub async fn get_personal(
        &self,
        id: ImportListId,
        actor: &AuthPrincipal,
    ) -> Result<ImportListView, CoreError> {
        let conn = self.db.read().conn();
        let row = import_lists::Entity::find_by_id(id.as_i64())
            .filter(import_lists::Column::OwnerUserId.eq(actor.user_id.to_string()))
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Import list {} not found", id.as_i64())))?;
        model_to_view(row, Vec::new())
    }

    /// Creates a personal import list owned strictly by `actor.user_id`.
    pub async fn create_personal(
        &self,
        input: CreatePersonalImportListInput,
        actor: &AuthPrincipal,
    ) -> Result<ImportListView, CoreError> {
        reject_personal_arbitrary_feed(input.provider)?;
        if input.action == ImportListAction::AddToLibrary {
            return Err(CoreError::Forbidden(
                "Personal import lists cannot automatically add items to server libraries"
                    .to_string(),
            ));
        }
        if !(1..=PERSONAL_MAX_ITEMS_PER_SYNC).contains(&input.max_items_per_sync) {
            return Err(CoreError::validation(
                format!("max_items_per_sync must be between 1 and {PERSONAL_MAX_ITEMS_PER_SYNC}"),
                Some("max_items_per_sync"),
            ));
        }
        let max_items = input.max_items_per_sync;
        let sync_interval = input.sync_interval_minutes;
        let request_user_id =
            (input.action == ImportListAction::CreateRequest).then_some(actor.user_id);
        let name = validate_common_fields(
            &input.name,
            input.action,
            max_items,
            sync_interval,
            input.min_rating,
            input.min_year,
            request_user_id,
        )?;
        validate_provider_config(input.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config).map_err(|e| {
            CoreError::validation(format!("Invalid config JSON: {e}"), Some("config"))
        })?;

        let grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "oauth_grant_id"))
            .transpose()?;
        let has_explicit_override = input
            .secret_override
            .as_ref()
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        if grant_id.is_some() && has_explicit_override {
            return Err(CoreError::validation(
                "Cannot provide both an OAuth grant ID and secret_override",
                Some("secret_override"),
            ));
        }

        let mut claimed_grant = None;
        let secret_plain: Option<Zeroizing<String>> = if let Some(ref gid) = grant_id {
            let (grant, secret) = self
                .claim_provider_grant_secret(gid, input.provider, Some(actor.user_id))
                .await?;
            claimed_grant = Some((gid.clone(), grant));
            Some(secret)
        } else {
            let candidate = input
                .secret_override
                .map(|s| Zeroizing::new(s.expose_secret().to_string()))
                .filter(|s| !s.trim().is_empty());
            if let Some(ref plain) = candidate {
                validate_provider_secret(input.provider, &input.config, plain)?;
            }
            candidate.map(|s| Zeroizing::new(s.trim().to_string()))
        };

        ensure_required_provider_secret(input.provider, input.enabled, secret_plain.is_some())?;

        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let store = self.config_store();
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let action = input.action;
        let owner_uid_str = actor_id.to_string();

        let created_id = match self
            .db
            .write_tx(|tx| {
                let store = store.clone();
                let owner_uid_str = owner_uid_str.clone();
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?;
                    ensure_personal_actor_perms(resolved.as_ref(), action)?;
                    ensure_personal_request_delegation_safe_tx(
                        tx,
                        &store,
                        actor_id,
                        &actor_perms,
                        actor_is_scoped_key,
                        resolved.as_ref(),
                        action,
                    )
                    .await?;
                    // Serialize concurrent creates per user under PostgreSQL READ COMMITTED.
                    let lock_key = format!("marquee:personal_list:user:{owner_uid_str}");
                    acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                    let max_lists = store
                        .get_json_tx::<ImportListsSettings>(tx, CONFIG_KEY_IMPORT_LISTS_SETTINGS)
                        .await?
                        .unwrap_or_default()
                        .max_personal_lists_per_user
                        .clamp(MIN_MAX_PERSONAL_LISTS_PER_USER, MAX_MAX_PERSONAL_LISTS_PER_USER)
                        as u64;
                    let current_count = import_lists::Entity::find()
                        .filter(import_lists::Column::OwnerUserId.eq(&owner_uid_str))
                        .count(tx)
                        .await?;
                    if current_count >= max_lists {
                        return Err(CoreError::validation(
                            format!("Personal import list limit reached ({max_lists} max)"),
                            Some("name"),
                        ));
                    }
                    let am = import_lists::ActiveModel {
                        name: Set(name),
                        provider: Set(input.provider.as_str().to_string()),
                        enabled: Set(input.enabled),
                        action: Set(action.as_str().to_string()),
                        media_filter: Set(input.media_filter.as_str().to_string()),
                        config_json: Set(config_json),
                        secret_enc: Set(None),
                        show_on_discover: Set(input.show_on_discover),
                        discover_sort_order: Set(input.discover_sort_order),
                        owner_user_id: Set(Some(owner_uid_str)),
                        shared_with_users: Set(false),
                        sync_level: Set("disabled".to_string()),
                        target_library_id: Set(None),
                        quality_profile_id: Set(None),
                        root_folder_id: Set(None),
                        monitored: Set(false),
                        search_on_add: Set(false),
                        min_rating: Set(input.min_rating),
                        min_year: Set(input.min_year),
                        max_items_per_sync: Set(max_items),
                        sync_interval_minutes: Set(sync_interval),
                        request_user_id: Set(request_user_id.map(|u| u.to_string())),
                        last_synced_at: Set(None),
                        last_sync_status: Set(None),
                        last_sync_error: Set(None),
                        last_item_count: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    };
                    let inserted = am.insert(tx).await?;
                    if let Some(plain) = secret_plain {
                        let aad = import_list_secret_aad(inserted.id);
                        let enc = secret_key
                            .encrypt_with_aad(&plain, aad.as_bytes())
                            .map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!("Encrypt secret failed: {e}"))
                            })?;
                        let mut up: import_lists::ActiveModel = inserted.clone().into();
                        up.secret_enc = Set(Some(enc));
                        up.update(tx).await?;
                    }
                    Ok::<i64, CoreError>(inserted.id)
                })
            })
            .await
        {
            Ok(id) => id,
            Err(err) => {
                if let Some((gid, grant)) = claimed_grant {
                    self.restore_provider_grant(&gid, grant).await;
                }
                return Err(err);
            }
        };

        self.get_personal(ImportListId::new(created_id), actor).await
    }

    /// Updates a personal import list strictly owned by `actor.user_id`.
    pub async fn update_personal(
        &self,
        id: ImportListId,
        input: UpdatePersonalImportListInput,
        actor: &AuthPrincipal,
    ) -> Result<ImportListView, CoreError> {
        let existing = self.get_personal(id, actor).await?;
        reject_personal_arbitrary_feed(existing.provider)?;
        if input.action == ImportListAction::AddToLibrary {
            return Err(CoreError::Forbidden(
                "Personal import lists cannot automatically add items to server libraries"
                    .to_string(),
            ));
        }
        if !(1..=PERSONAL_MAX_ITEMS_PER_SYNC).contains(&input.max_items_per_sync) {
            return Err(CoreError::validation(
                format!("max_items_per_sync must be between 1 and {PERSONAL_MAX_ITEMS_PER_SYNC}"),
                Some("max_items_per_sync"),
            ));
        }
        let max_items = input.max_items_per_sync;
        let sync_interval = input.sync_interval_minutes;
        let request_user_id =
            (input.action == ImportListAction::CreateRequest).then_some(actor.user_id);
        let name = validate_common_fields(
            &input.name,
            input.action,
            max_items,
            sync_interval,
            input.min_rating,
            input.min_year,
            request_user_id,
        )?;
        validate_provider_config(existing.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config).map_err(|e| {
            CoreError::validation(format!("Invalid config JSON: {e}"), Some("config"))
        })?;

        let clear_secret_flag = input.clear_secret.unwrap_or(false);
        let grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "oauth_grant_id"))
            .transpose()?;
        let has_non_empty_override = input
            .secret_override
            .as_ref()
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        if clear_secret_flag && (has_non_empty_override || grant_id.is_some()) {
            return Err(CoreError::validation(
                "Cannot provide a new secret while clear_secret is true",
                Some("secret_override"),
            ));
        }
        if grant_id.is_some() && input.secret_override.is_some() {
            return Err(CoreError::validation(
                "Cannot combine an OAuth grant ID with secret_override",
                Some("secret_override"),
            ));
        }

        let mut claimed_grant = None;
        let secret_override: Option<Zeroizing<String>> = if clear_secret_flag {
            Some(Zeroizing::new(String::new()))
        } else if let Some(ref gid) = grant_id {
            let (grant, secret) = self
                .claim_provider_grant_secret(gid, existing.provider, Some(actor.user_id))
                .await?;
            claimed_grant = Some((gid.clone(), grant));
            Some(secret)
        } else {
            let candidate = input
                .secret_override
                .map(|s| Zeroizing::new(s.expose_secret().to_string()));
            if let Some(ref plain) = candidate
                && !plain.trim().is_empty()
            {
                validate_provider_secret(existing.provider, &input.config, plain)?;
            }
            candidate
        };

        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let store = self.config_store();
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let expected_provider = existing.provider;
        let requested_config_for_guard = input.config.clone();
        let action = input.action;

        if let Err(err) = self
            .db
            .write_tx(|tx| {
                let store = store.clone();
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?;
                    ensure_personal_actor_perms(resolved.as_ref(), action)?;
                    ensure_personal_request_delegation_safe_tx(
                        tx,
                        &store,
                        actor_id,
                        &actor_perms,
                        actor_is_scoped_key,
                        resolved.as_ref(),
                        action,
                    )
                    .await?;
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .filter(import_lists::Column::OwnerUserId.eq(actor_id.to_string()))
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Import list {} not found", id.as_i64()))
                        })?;
                    if secret_override.is_none() {
                        ensure_saved_secret_reuse_safe(
                            expected_provider,
                            &row,
                            &requested_config_for_guard,
                        )?;
                    }
                    let will_have_secret = match &secret_override {
                        Some(raw) => !raw.trim().is_empty(),
                        None => row
                            .secret_enc
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty()),
                    };
                    ensure_required_provider_secret(
                        expected_provider,
                        input.enabled,
                        will_have_secret,
                    )?;
                    let mut am: import_lists::ActiveModel = row.into();
                    am.name = Set(name);
                    am.enabled = Set(input.enabled);
                    am.action = Set(action.as_str().to_string());
                    am.media_filter = Set(input.media_filter.as_str().to_string());
                    am.config_json = Set(config_json);
                    if let Some(raw_secret) = secret_override {
                        let trimmed = raw_secret.trim();
                        if trimmed.is_empty() {
                            am.secret_enc = Set(None);
                        } else {
                            let aad = import_list_secret_aad(id.as_i64());
                            let enc = secret_key
                                .encrypt_with_aad(trimmed, aad.as_bytes())
                                .map_err(|e| {
                                    CoreError::Internal(anyhow::anyhow!(
                                        "Encrypt secret failed: {e}"
                                    ))
                                })?;
                            am.secret_enc = Set(Some(enc));
                        }
                    }
                    am.show_on_discover = Set(input.show_on_discover);
                    am.discover_sort_order = Set(input.discover_sort_order);
                    am.shared_with_users = Set(false);
                    am.sync_level = Set("disabled".to_string());
                    am.target_library_id = Set(None);
                    am.quality_profile_id = Set(None);
                    am.root_folder_id = Set(None);
                    am.monitored = Set(false);
                    am.search_on_add = Set(false);
                    am.min_rating = Set(input.min_rating);
                    am.min_year = Set(input.min_year);
                    am.max_items_per_sync = Set(max_items);
                    am.sync_interval_minutes = Set(sync_interval);
                    am.request_user_id = Set(request_user_id.map(|u| u.to_string()));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            if let Some((gid, grant)) = claimed_grant {
                self.restore_provider_grant(&gid, grant).await;
            }
            return Err(err);
        }

        self.get_personal(id, actor).await
    }

    /// Deletes a personal import list strictly owned by `actor.user_id`.
    pub async fn delete_personal(
        &self,
        id: ImportListId,
        actor: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let deleted = self
            .db
            .write_tx(|tx| {
                let owner_uid = actor_id.to_string();
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?;
                    ensure_personal_actor_perms(resolved.as_ref(), ImportListAction::BrowseOnly)?;
                    let res = import_lists::Entity::delete_many()
                        .filter(import_lists::Column::Id.eq(id.as_i64()))
                        .filter(import_lists::Column::OwnerUserId.eq(owner_uid))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;
        if deleted == 0 {
            return Err(CoreError::NotFound(format!(
                "Import list {} not found",
                id.as_i64()
            )));
        }
        Ok(())
    }

    /// Sets a user's personal Show/Hide override for a visible enabled Discover global server list.
    pub async fn set_shared_list_visibility(
        &self,
        id: ImportListId,
        hidden: bool,
        actor: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let uid = actor_id.to_string();
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let uid = uid.clone();
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?
                    .ok_or_else(|| {
                        CoreError::Forbidden("Active user required".to_string())
                    })?;
                    let is_admin = resolved.is_effective_admin;
                    if !is_admin
                        && !resolved.permissions.contains("library.view")
                        && !resolved.permissions.contains("requests.create")
                    {
                        return Err(CoreError::Forbidden(
                            "Changing shared list visibility requires 'library.view' or 'requests.create' permission"
                                .to_string(),
                        ));
                    }
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .filter(import_lists::Column::OwnerUserId.is_null())
                        .filter(import_lists::Column::Enabled.eq(true))
                        .filter(import_lists::Column::ShowOnDiscover.eq(true))
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Import list {} not found", id.as_i64()))
                        })?;
                    if !row.shared_with_users && !is_admin {
                        return Err(CoreError::NotFound(format!(
                            "Import list {} not found",
                            id.as_i64()
                        )));
                    }
                    user_import_list_preferences::Entity::insert(
                        user_import_list_preferences::ActiveModel {
                            user_id: Set(uid),
                            import_list_id: Set(id.as_i64()),
                            hidden: Set(hidden),
                            updated_at: Set(now),
                        },
                    )
                    .on_conflict(
                        OnConflict::columns([
                            user_import_list_preferences::Column::UserId,
                            user_import_list_preferences::Column::ImportListId,
                        ])
                        .update_columns([
                            user_import_list_preferences::Column::Hidden,
                            user_import_list_preferences::Column::UpdatedAt,
                        ])
                        .to_owned(),
                    )
                    .exec(tx)
                    .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }
}

fn ensure_required_provider_secret(
    provider: ImportListProviderType,
    enabled: bool,
    has_secret: bool,
) -> Result<(), CoreError> {
    if !enabled || has_secret {
        return Ok(());
    }
    if provider == ImportListProviderType::Plex {
        return Err(CoreError::validation(
            "Enabled Plex import lists require an X-Plex-Token or Plex Watchlist RSS URL",
            Some("secret_override"),
        ));
    }
    if provider == ImportListProviderType::MdbList {
        return Err(CoreError::validation(
            "Enabled personal MDBList import lists require OAuth authentication or a personal MDBList API key",
            Some("secret_override"),
        ));
    }
    if matches!(
        provider,
        ImportListProviderType::Simkl
            | ImportListProviderType::AniList
            | ImportListProviderType::MyAnimeList
    ) {
        return Err(CoreError::validation(
            format!(
                "Enabled {} import lists require OAuth authentication",
                provider.as_str()
            ),
            Some("oauth_grant_id"),
        ));
    }
    Ok(())
}

fn ensure_personal_actor_perms(
    actor: Option<&crate::iam::anti_escalation::ResolvedActor>,
    action: ImportListAction,
) -> Result<(), CoreError> {
    let Some(actor) = actor else {
        return Err(CoreError::Forbidden(
            "Managing personal import lists requires an active user".to_string(),
        ));
    };
    if !actor.permissions.contains("lists.personal") {
        return Err(CoreError::Forbidden(
            "Managing personal import lists requires 'lists.personal' permission".to_string(),
        ));
    }
    if action == ImportListAction::CreateRequest
        && !actor.permissions.contains("requests.create")
        && !actor.permissions.contains("requests.manage")
    {
        return Err(CoreError::Forbidden(
            "Auto-request personal lists require 'requests.create' or 'requests.manage' permission"
                .to_string(),
        ));
    }
    Ok(())
}

async fn ensure_personal_request_delegation_safe_tx(
    tx: &sea_orm::DatabaseTransaction,
    store: &ConfigStore,
    actor_id: marquee_domain::UserId,
    actor_perms: &std::collections::BTreeSet<String>,
    actor_is_scoped_key: bool,
    resolved: Option<&crate::iam::anti_escalation::ResolvedActor>,
    action: ImportListAction,
) -> Result<(), CoreError> {
    if action != ImportListAction::CreateRequest || !actor_is_scoped_key {
        return Ok(());
    }
    let Some(actor_ctx) = resolved else {
        return Err(CoreError::Forbidden(
            "Managing personal import lists requires an active user".to_string(),
        ));
    };
    let target_principal = IamService::validate_actor_delegates_to_user_tx(
        tx,
        Some(actor_id),
        Some(actor_perms),
        actor_is_scoped_key,
        actor_id,
        &["requests.create", "requests.manage"],
        "Account does not hold 'requests.create' or 'requests.manage' permission",
        &[],
    )
    .await?;
    if let Some(ref live_principal) = actor_ctx.principal {
        RequestUserPrivilegeGuard::new(store.clone())
            .ensure_actor_can_manage_target_user_tx(tx, live_principal, &target_principal)
            .await?;
    }
    Ok(())
}


