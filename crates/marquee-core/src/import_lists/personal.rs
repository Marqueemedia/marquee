//! Personal per-user Import Lists CRUD, shared server list Show/Hide preferences,
//! and one-time legacy `user_watchlist_links` migration.
//!
//! Owns `ImportListService` methods for self-service user lists (`list_account_lists`,
//! `get_personal`, `create_personal`, `update_personal`, `delete_personal`,
//! `set_shared_list_visibility`, and `migrate_legacy_watchlist_links_if_needed`).
//! Does *not* own global admin list CRUD (`import_lists::service`) or Core IAM tables (`iam/`).
//! Invariants: personal lists always stamp `owner_user_id = actor.user_id`, force
//! `shared_with_users = false`, reject `AddToLibrary`, clamp `max_items_per_sync <= 100` and
//! `sync_interval_minutes >= 60`, enforce `max_personal_lists_per_user` (default 15), and verify
//! live-DB `lists.personal` (plus `requests.create`/`requests.manage` for `CreateRequest`) inside `write_tx`.

use std::collections::HashMap;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{import_lists, user_import_list_preferences, user_watchlist_links};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
    sea_query::OnConflict,
};
use secrecy::ExposeSecret;
use secrecy::zeroize::Zeroizing;

use super::ImportListService;
use super::settings::{MAX_MAX_PERSONAL_LISTS_PER_USER, MIN_MAX_PERSONAL_LISTS_PER_USER};
use super::types::{
    AccountListsOverview, CreatePersonalImportListInput, ImportListView,
    SharedImportListPreferenceView, UpdatePersonalImportListInput, model_to_view,
};
use super::validation::{
    ensure_saved_secret_reuse_safe, import_list_secret_aad, validate_common_fields,
    validate_provider_config, validate_provider_secret,
};
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::error::CoreError;
use crate::iam::resolve_actor_context_tx;

const PERSONAL_MAX_ITEMS_PER_SYNC: i32 = 100;
const PERSONAL_MIN_SYNC_INTERVAL_MINUTES: i32 = 60;

impl ImportListService {
    /// Returns the caller's personal lists and all visible shared global server lists along with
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

        let mut shared_lists = Vec::with_capacity(global_rows.len());
        for row in global_rows {
            let Ok(provider) = ImportListProviderType::from_str(&row.provider) else {
                continue;
            };
            shared_lists.push(SharedImportListPreferenceView {
                id: ImportListId::new(row.id),
                name: row.name,
                provider,
                item_count: row.last_item_count,
                last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
                hidden: hidden_by_list.get(&row.id).copied().unwrap_or(false),
                shared_with_users: row.shared_with_users,
            });
        }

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
        if input.action == ImportListAction::AddToLibrary {
            return Err(CoreError::Forbidden(
                "Personal import lists cannot automatically add items to server libraries"
                    .to_string(),
            ));
        }
        let max_items = input.max_items_per_sync.clamp(1, PERSONAL_MAX_ITEMS_PER_SYNC);
        let sync_interval = input
            .sync_interval_minutes
            .max(PERSONAL_MIN_SYNC_INTERVAL_MINUTES);
        let request_user_id = (input.action == ImportListAction::CreateRequest).then_some(actor.user_id);
        let name = validate_common_fields(
            &input.name,
            input.action,
            max_items,
            sync_interval,
            request_user_id,
        )?;
        validate_provider_config(input.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config).map_err(|e| {
            CoreError::validation(format!("Invalid config JSON: {e}"), Some("config"))
        })?;

        let settings = self.get_settings().await?;
        let max_lists = settings
            .max_personal_lists_per_user
            .clamp(MIN_MAX_PERSONAL_LISTS_PER_USER, MAX_MAX_PERSONAL_LISTS_PER_USER) as u64;

        let grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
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
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let action = input.action;
        let owner_uid_str = actor_id.to_string();

        let created_id = match self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?;
                    ensure_personal_actor_perms(resolved.as_ref(), action)?;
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
                        owner_user_id: Set(Some(owner_uid_str.clone())),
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
        if input.action == ImportListAction::AddToLibrary {
            return Err(CoreError::Forbidden(
                "Personal import lists cannot automatically add items to server libraries"
                    .to_string(),
            ));
        }
        let max_items = input.max_items_per_sync.clamp(1, PERSONAL_MAX_ITEMS_PER_SYNC);
        let sync_interval = input
            .sync_interval_minutes
            .max(PERSONAL_MIN_SYNC_INTERVAL_MINUTES);
        let request_user_id = (input.action == ImportListAction::CreateRequest).then_some(actor.user_id);
        let name = validate_common_fields(
            &input.name,
            input.action,
            max_items,
            sync_interval,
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
            .map(str::to_string);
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
        let actor_id = actor.user_id;
        let actor_perms = actor.permissions.clone();
        let actor_is_scoped_key = matches!(actor.auth_method, AuthMethod::ApiKey { scoped: true });
        let expected_provider = existing.provider;
        let requested_config_for_guard = input.config.clone();
        let action = input.action;

        if let Err(err) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let resolved = resolve_actor_context_tx(
                        tx,
                        Some(actor_id),
                        Some(&actor_perms),
                        actor_is_scoped_key,
                    )
                    .await?;
                    ensure_personal_actor_perms(resolved.as_ref(), action)?;
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .filter(import_lists::Column::OwnerUserId.eq(actor_id.to_string()))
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
        let deleted = self
            .db
            .write_tx(|tx| {
                let owner_uid = actor.user_id.to_string();
                Box::pin(async move {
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

    /// Sets a user's personal Show/Hide override for a visible global server list.
    pub async fn set_shared_list_visibility(
        &self,
        id: ImportListId,
        hidden: bool,
        actor: &AuthPrincipal,
    ) -> Result<(), CoreError> {
        let is_admin = actor.is_effective_admin();
        let uid = actor.user_id.to_string();
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx(|tx| {
                let uid = uid.clone();
                Box::pin(async move {
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .filter(import_lists::Column::OwnerUserId.is_null())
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

    /// One-time migration copying existing `user_watchlist_links` (`mdblist`, `trakt`) into
    /// personal `import_lists` rows so existing users seamlessly keep their connections inside
    /// the unified **My Lists** section.
    pub async fn migrate_legacy_watchlist_links_if_needed(&self) -> Result<usize, CoreError> {
        let mut settings = self.get_settings().await?;
        if settings.legacy_watchlist_migrated {
            return Ok(0);
        }

        let links = user_watchlist_links::Entity::find()
            .all(self.db.read().conn())
            .await?;
        let mut migrated = 0usize;
        let now = Utc::now().fixed_offset();

        for link in links {
            let Ok(provider) = ImportListProviderType::from_str(&link.provider) else {
                continue;
            };
            if !matches!(
                provider,
                ImportListProviderType::Trakt | ImportListProviderType::MdbList
            ) {
                continue;
            }
            if link.api_key_enc.trim().is_empty() {
                continue;
            }
            let primary_aad = if link.provider == "trakt" {
                format!("user_watchlist_links:{}:trakt:oauth_token", link.user_id)
            } else {
                format!(
                    "user_watchlist_links:{}:{}:api_key",
                    link.user_id, link.provider
                )
            };
            let legacy_aad = format!("user_identity:{}:{}", link.user_id, link.provider);
            let decrypted = self
                .secret_key
                .decrypt_with_aad(&link.api_key_enc, primary_aad.as_bytes())
                .or_else(|_| {
                    self.secret_key
                        .decrypt_with_aad(&link.api_key_enc, legacy_aad.as_bytes())
                });
            let Ok(secret_plain) = decrypted else {
                tracing::warn!(
                    user_id = %link.user_id,
                    provider = %link.provider,
                    "Skipped migrating legacy watchlist link because secret decryption failed"
                );
                continue;
            };

            let (name, config_json) = match provider {
                ImportListProviderType::Trakt => (
                    "My Trakt Watchlist".to_string(),
                    serde_json::json!({
                        "list_kind": "user",
                        "user_feed": "watchlist",
                        "media_scope": "all",
                        "limit": 100
                    })
                    .to_string(),
                ),
                ImportListProviderType::MdbList => (
                    "My MDBList Watchlist".to_string(),
                    serde_json::json!({ "limit": 100 }).to_string(),
                ),
                _ => continue,
            };

            let action = if link.auto_request_enabled {
                ImportListAction::CreateRequest
            } else {
                ImportListAction::BrowseOnly
            };
            let user_id_str = link.user_id.clone();
            let secret_key = self.secret_key.clone();
            let plain_val = Zeroizing::new(secret_plain.expose_secret().to_string());

            let created = self
                .db
                .write_tx(|tx| {
                    let uid = user_id_str.clone();
                    let name = name.clone();
                    let config_json = config_json.clone();
                    let plain_val = plain_val.clone();
                    let secret_key = secret_key.clone();
                    Box::pin(async move {
                        let exists = import_lists::Entity::find()
                            .filter(import_lists::Column::OwnerUserId.eq(&uid))
                            .filter(import_lists::Column::Provider.eq(provider.as_str()))
                            .count(tx)
                            .await?
                            > 0;
                        if exists {
                            user_watchlist_links::Entity::delete_by_id(link.id)
                                .exec(tx)
                                .await?;
                            return Ok::<bool, CoreError>(false);
                        }
                        let inserted = import_lists::ActiveModel {
                            name: Set(name),
                            provider: Set(provider.as_str().to_string()),
                            enabled: Set(true),
                            action: Set(action.as_str().to_string()),
                            media_filter: Set(ImportListMediaFilter::All.as_str().to_string()),
                            config_json: Set(config_json),
                            secret_enc: Set(None),
                            show_on_discover: Set(true),
                            discover_sort_order: Set(100),
                            owner_user_id: Set(Some(uid.clone())),
                            shared_with_users: Set(false),
                            sync_level: Set("disabled".to_string()),
                            target_library_id: Set(None),
                            quality_profile_id: Set(None),
                            root_folder_id: Set(None),
                            monitored: Set(false),
                            search_on_add: Set(false),
                            min_rating: Set(None),
                            min_year: Set(None),
                            max_items_per_sync: Set(PERSONAL_MAX_ITEMS_PER_SYNC),
                            sync_interval_minutes: Set(PERSONAL_MIN_SYNC_INTERVAL_MINUTES),
                            request_user_id: Set(if action == ImportListAction::CreateRequest {
                                Some(uid)
                            } else {
                                None
                            }),
                            last_synced_at: Set(link.last_synced_at),
                            last_sync_status: Set(None),
                            last_sync_error: Set(None),
                            last_item_count: Set(0),
                            created_at: Set(now),
                            updated_at: Set(now),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        let aad = import_list_secret_aad(inserted.id);
                        let enc = secret_key
                            .encrypt_with_aad(&plain_val, aad.as_bytes())
                            .map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!("Encrypt secret failed: {e}"))
                            })?;
                        let mut up: import_lists::ActiveModel = inserted.into();
                        up.secret_enc = Set(Some(enc));
                        up.update(tx).await?;
                        user_watchlist_links::Entity::delete_by_id(link.id)
                            .exec(tx)
                            .await?;
                        Ok::<bool, CoreError>(true)
                    })
                })
                .await?;
            if created {
                migrated += 1;
            }
        }

        settings.legacy_watchlist_migrated = true;
        self.save_settings(&settings).await?;
        Ok(migrated)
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
