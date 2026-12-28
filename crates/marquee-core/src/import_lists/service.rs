//! Import list CRUD and secret encryption.
//!
//! Owns `import_lists` and `import_list_tags` persistence (`list`, `get`, `create_for_actor`,
//! `update_for_actor`, `delete`, `delete_for_actor`). Does *not* own provider construction
//! (`provider_factory.rs`), exclusions (`targets/`), or sync execution (`sync/`).
//! Invariants: enforces live-DB RBAC, required OAuth/Plex secrets, `tag_ids <= 100` chunked
//! lookups, PG row locking on updates, and anti-exfiltration saved-secret guards inside `write_tx`.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::{import_list_tags, import_lists, tags};
use marquee_domain::{ImportListAction, ImportListId, ImportListProviderType, ImportListSyncLevel, TagId};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set,
    sea_query::OnConflict,
};
use secrecy::ExposeSecret;
use secrecy::zeroize::Zeroizing;

use super::ImportListService;
use super::types::{CreateImportListInput, ImportListView, UpdateImportListInput, model_to_view};
use super::validation::{
    ensure_saved_secret_reuse_safe, import_list_secret_aad, validate_common_fields,
    validate_import_list_actor_and_target_tx, validate_import_list_target_fks_tx,
    validate_oauth_handle, validate_provider_config, validate_provider_secret, validate_tag_ids,
};
use crate::auth::{AuthMethod, AuthPrincipal};
use crate::error::CoreError;
use crate::iam::resolve_actor_context_tx;

impl ImportListService {
    /// Lists global (admin-managed) import lists where `owner_user_id IS NULL`.
    pub async fn list(&self) -> Result<Vec<ImportListView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = import_lists::Entity::find()
            .filter(import_lists::Column::OwnerUserId.is_null())
            .order_by_asc(import_lists::Column::DiscoverSortOrder)
            .order_by_asc(import_lists::Column::Name)
            .all(conn)
            .await?;
        let tag_rows = import_list_tags::Entity::find().all(conn).await?;
        let mut tags_by_list: HashMap<i64, Vec<TagId>> = HashMap::new();
        for tr in tag_rows {
            tags_by_list
                .entry(tr.import_list_id)
                .or_default()
                .push(TagId::new(tr.tag_id));
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let tids = tags_by_list.remove(&r.id).unwrap_or_default();
            out.push(model_to_view(r, tids)?);
        }
        Ok(out)
    }

    /// Lists all enabled import lists (both global and personal) for background sync scheduling.
    pub(super) async fn list_all_enabled(&self) -> Result<Vec<ImportListView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = import_lists::Entity::find()
            .filter(import_lists::Column::Enabled.eq(true))
            .order_by_asc(import_lists::Column::DiscoverSortOrder)
            .order_by_asc(import_lists::Column::Name)
            .all(conn)
            .await?;
        let tag_rows = import_list_tags::Entity::find().all(conn).await?;
        let mut tags_by_list: HashMap<i64, Vec<TagId>> = HashMap::new();
        for tr in tag_rows {
            tags_by_list
                .entry(tr.import_list_id)
                .or_default()
                .push(TagId::new(tr.tag_id));
        }
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let tids = tags_by_list.remove(&r.id).unwrap_or_default();
            out.push(model_to_view(r, tids)?);
        }
        Ok(out)
    }

    /// Fetches a global (admin-managed) import list by ID; returns `NotFound` for personal lists.
    pub async fn get(&self, id: ImportListId) -> Result<ImportListView, CoreError> {
        let row = self.get_any(id).await?;
        if row.owner_user_id.is_some() {
            return Err(CoreError::NotFound(format!(
                "Import list {} not found",
                id.as_i64()
            )));
        }
        Ok(row)
    }

    /// Fetches any import list (global or personal) for internal sync/worker execution.
    pub(super) async fn get_any(&self, id: ImportListId) -> Result<ImportListView, CoreError> {
        let conn = self.db.read().conn();
        let row = import_lists::Entity::find_by_id(id.as_i64())
            .one(conn)
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Import list {} not found", id.as_i64())))?;
        let tag_ids: Vec<TagId> = import_list_tags::Entity::find()
            .filter(import_list_tags::Column::ImportListId.eq(id.as_i64()))
            .all(conn)
            .await?
            .into_iter()
            .map(|r| TagId::new(r.tag_id))
            .collect();
        model_to_view(row, tag_ids)
    }

    pub async fn create(&self, input: CreateImportListInput) -> Result<ImportListView, CoreError> {
        self.create_for_actor(input, None).await
    }

    /// Create an import list enforcing live-DB RBAC and anti-escalation for the acting principal.
    pub async fn create_for_actor(
        &self,
        input: CreateImportListInput,
        actor: Option<&AuthPrincipal>,
    ) -> Result<ImportListView, CoreError> {
        let name = validate_common_fields(
            &input.name,
            input.action,
            input.max_items_per_sync,
            input.sync_interval_minutes,
            input.min_rating,
            input.min_year,
            input.request_user_id,
        )?;
        validate_provider_config(input.provider, &input.config)?;
        let validated_tag_ids = validate_tag_ids(&input.tag_ids)?;
        let config_json = serde_json::to_string(&input.config).map_err(|e| {
            CoreError::validation(format!("Invalid config JSON: {e}"), Some("config"))
        })?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let actor_is_scoped_key = actor.is_some_and(|a| {
            matches!(a.auth_method, AuthMethod::ApiKey { scoped: true })
        });
        let trakt_grant_id = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "trakt_oauth_grant_id"))
            .transpose()?;
        let unified_grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "oauth_grant_id"))
            .transpose()?;
        if trakt_grant_id.is_some() && unified_grant_id.is_some() {
            return Err(CoreError::validation(
                "Cannot provide both trakt_oauth_grant_id and oauth_grant_id",
                Some("oauth_grant_id"),
            ));
        }
        let has_explicit_override = input
            .secret_override
            .as_ref()
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        if (trakt_grant_id.is_some() || unified_grant_id.is_some()) && has_explicit_override {
            return Err(CoreError::validation(
                "Cannot provide both an OAuth grant ID and secret_override",
                Some("secret_override"),
            ));
        }
        let mut claimed_provider_grant = None;
        let secret_plain: Option<Zeroizing<String>> = if let Some(ref grant_id) = unified_grant_id {
            let (grant, secret) = self
                .claim_provider_grant_secret(grant_id, input.provider, actor_id)
                .await?;
            claimed_provider_grant = Some((grant_id.clone(), grant));
            Some(secret)
        } else if let Some(ref grant_id) = trakt_grant_id {
            if input.provider != ImportListProviderType::Trakt {
                return Err(CoreError::validation(
                    "trakt_oauth_grant_id is only valid for Trakt import lists",
                    Some("trakt_oauth_grant_id"),
                ));
            }
            let (grant, secret) = self
                .claim_provider_grant_secret(grant_id, ImportListProviderType::Trakt, actor_id)
                .await?;
            claimed_provider_grant = Some((grant_id.clone(), grant));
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
        if input.provider == ImportListProviderType::Plex && input.enabled && secret_plain.is_none()
        {
            return Err(CoreError::validation(
                "Enabled Plex import lists require an X-Plex-Token or Plex Watchlist RSS URL",
                Some("secret_override"),
            ));
        }
        if matches!(
            input.provider,
            ImportListProviderType::Simkl
                | ImportListProviderType::AniList
                | ImportListProviderType::MyAnimeList
        ) && input.enabled
            && secret_plain.is_none()
        {
            return Err(CoreError::validation(
                format!(
                    "Enabled {} import lists require OAuth authentication",
                    input.provider.as_str()
                ),
                Some("oauth_grant_id"),
            ));
        }
        let effective_sync_level = if input.action == ImportListAction::AddToLibrary {
            input.sync_level
        } else {
            ImportListSyncLevel::Disabled
        };

        let config_store = self.settings.config_store();
        let created_id = match self
            .db
            .write_tx(|tx| {
                let config_store = config_store.clone();
                Box::pin(async move {
                    validate_import_list_actor_and_target_tx(
                        tx,
                        &config_store,
                        actor_id,
                        actor_perms.as_ref(),
                        actor_is_scoped_key,
                        input.action,
                        effective_sync_level,
                        input.search_on_add,
                        input.request_user_id,
                    )
                    .await?;
                    validate_import_list_target_fks_tx(
                        tx,
                        input.target_library_id,
                        input.quality_profile_id,
                        input.root_folder_id,
                    )
                    .await?;
                    let am = import_lists::ActiveModel {
                        name: Set(name),
                        provider: Set(input.provider.as_str().to_string()),
                        enabled: Set(input.enabled),
                        action: Set(input.action.as_str().to_string()),
                        media_filter: Set(input.media_filter.as_str().to_string()),
                        config_json: Set(config_json),
                        secret_enc: Set(None),
                        show_on_discover: Set(input.show_on_discover),
                        discover_sort_order: Set(input.discover_sort_order),
                        owner_user_id: Set(None),
                        shared_with_users: Set(input.shared_with_users),
                        sync_level: Set(effective_sync_level.as_str().to_string()),
                        target_library_id: Set(input.target_library_id.map(|v| v.as_i64())),
                        quality_profile_id: Set(input.quality_profile_id.map(|v| v.as_i64())),
                        root_folder_id: Set(input.root_folder_id.map(|v| v.as_i64())),
                        monitored: Set(input.monitored),
                        search_on_add: Set(input.search_on_add),
                        min_rating: Set(input.min_rating),
                        min_year: Set(input.min_year),
                        max_items_per_sync: Set(input.max_items_per_sync),
                        sync_interval_minutes: Set(input.sync_interval_minutes),
                        request_user_id: Set(input.request_user_id.map(|u| u.to_string())),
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
                    replace_list_tags_tx(tx, inserted.id, &validated_tag_ids).await?;
                    Ok::<i64, CoreError>(inserted.id)
                })
            })
            .await
        {
            Ok(id) => id,
            Err(err) => {
                if let Some((grant_id, grant)) = claimed_provider_grant {
                    self.restore_provider_grant(&grant_id, grant).await;
                }
                return Err(err);
            }
        };

        self.get(ImportListId::new(created_id)).await
    }

    pub async fn update(
        &self,
        id: ImportListId,
        input: UpdateImportListInput,
    ) -> Result<ImportListView, CoreError> {
        self.update_for_actor(id, input, None).await
    }

    /// Update an import list enforcing live-DB RBAC and anti-escalation for the acting principal.
    pub async fn update_for_actor(
        &self,
        id: ImportListId,
        input: UpdateImportListInput,
        actor: Option<&AuthPrincipal>,
    ) -> Result<ImportListView, CoreError> {
        let existing = self.get(id).await?;
        let name = validate_common_fields(
            &input.name,
            input.action,
            input.max_items_per_sync,
            input.sync_interval_minutes,
            input.min_rating,
            input.min_year,
            input.request_user_id,
        )?;
        validate_provider_config(existing.provider, &input.config)?;
        let validated_tag_ids = validate_tag_ids(&input.tag_ids)?;
        let config_json = serde_json::to_string(&input.config).map_err(|e| {
            CoreError::validation(format!("Invalid config JSON: {e}"), Some("config"))
        })?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let actor_is_scoped_key = actor.is_some_and(|a| {
            matches!(a.auth_method, AuthMethod::ApiKey { scoped: true })
        });
        let clear_secret_flag = input.clear_secret.unwrap_or(false);
        let trakt_grant_id = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "trakt_oauth_grant_id"))
            .transpose()?;
        let unified_grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| validate_oauth_handle(s, "oauth_grant_id"))
            .transpose()?;
        if trakt_grant_id.is_some() && unified_grant_id.is_some() {
            return Err(CoreError::validation(
                "Cannot provide both trakt_oauth_grant_id and oauth_grant_id",
                Some("oauth_grant_id"),
            ));
        }
        let has_non_empty_override = input
            .secret_override
            .as_ref()
            .is_some_and(|s| !s.expose_secret().trim().is_empty());
        let has_any_grant = trakt_grant_id.is_some() || unified_grant_id.is_some();
        if clear_secret_flag && (has_non_empty_override || has_any_grant) {
            return Err(CoreError::validation(
                "Cannot provide a new secret while clear_secret is true",
                Some("secret_override"),
            ));
        }
        if has_any_grant && input.secret_override.is_some() {
            return Err(CoreError::validation(
                "Cannot combine an OAuth grant ID with secret_override",
                Some("secret_override"),
            ));
        }
        let mut claimed_provider_grant = None;
        let secret_override: Option<Zeroizing<String>> = if clear_secret_flag {
            Some(Zeroizing::new(String::new()))
        } else if let Some(ref grant_id) = unified_grant_id {
            let (grant, secret) = self
                .claim_provider_grant_secret(grant_id, existing.provider, actor_id)
                .await?;
            claimed_provider_grant = Some((grant_id.clone(), grant));
            Some(secret)
        } else if let Some(ref grant_id) = trakt_grant_id {
            if existing.provider != ImportListProviderType::Trakt {
                return Err(CoreError::validation(
                    "trakt_oauth_grant_id is only valid for Trakt import lists",
                    Some("trakt_oauth_grant_id"),
                ));
            }
            let (grant, secret) = self
                .claim_provider_grant_secret(grant_id, ImportListProviderType::Trakt, actor_id)
                .await?;
            claimed_provider_grant = Some((grant_id.clone(), grant));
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
        let requested_config_for_guard = input.config.clone();
        let expected_provider = existing.provider;
        let effective_sync_level = if input.action == ImportListAction::AddToLibrary {
            input.sync_level
        } else {
            ImportListSyncLevel::Disabled
        };

        let config_store = self.settings.config_store();
        if let Err(err) = self
            .db
            .write_tx_retry(|tx| {
                let config_store = config_store.clone();
                let actor_perms = actor_perms.clone();
                let config_json = config_json.clone();
                let name = name.clone();
                let requested_config_for_guard = requested_config_for_guard.clone();
                let secret_key = secret_key.clone();
                let secret_override = secret_override.clone();
                let validated_tag_ids = validated_tag_ids.clone();
                Box::pin(async move {
                    validate_import_list_actor_and_target_tx(
                        tx,
                        &config_store,
                        actor_id,
                        actor_perms.as_ref(),
                        actor_is_scoped_key,
                        input.action,
                        effective_sync_level,
                        input.search_on_add,
                        input.request_user_id,
                    )
                    .await?;
                    validate_import_list_target_fks_tx(
                        tx,
                        input.target_library_id,
                        input.quality_profile_id,
                        input.root_folder_id,
                    )
                    .await?;
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .filter(import_lists::Column::OwnerUserId.is_null())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!("Import list {} not found", id.as_i64()))
                        })?;
                    // Anti-exfiltration guard inside write_tx on live DB row: whenever an existing
                    // saved secret would be preserved (`secret_override.is_none()`), refuse URL
                    // origin changes, HTTPS→HTTP downgrades, or Plex mode switches.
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
                    if expected_provider == ImportListProviderType::Plex
                        && input.enabled
                        && !will_have_secret
                    {
                        return Err(CoreError::validation(
                            "Enabled Plex import lists require an X-Plex-Token or Plex Watchlist RSS URL",
                            Some("secret_override"),
                        ));
                    }
                    if matches!(
                        expected_provider,
                        ImportListProviderType::Simkl
                            | ImportListProviderType::AniList
                            | ImportListProviderType::MyAnimeList
                    ) && input.enabled
                        && !will_have_secret
                    {
                        return Err(CoreError::validation(
                            format!(
                                "Enabled {} import lists require OAuth authentication",
                                expected_provider.as_str()
                            ),
                            Some("oauth_grant_id"),
                        ));
                    }
                    let mut am: import_lists::ActiveModel = row.into();
                    am.name = Set(name);
                    am.enabled = Set(input.enabled);
                    am.action = Set(input.action.as_str().to_string());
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
                    let effective_sync_level = if input.action == ImportListAction::AddToLibrary {
                        input.sync_level
                    } else {
                        ImportListSyncLevel::Disabled
                    };
                    am.show_on_discover = Set(input.show_on_discover);
                    am.discover_sort_order = Set(input.discover_sort_order);
                    am.shared_with_users = Set(input.shared_with_users);
                    am.sync_level = Set(effective_sync_level.as_str().to_string());
                    am.target_library_id = Set(input.target_library_id.map(|v| v.as_i64()));
                    am.quality_profile_id = Set(input.quality_profile_id.map(|v| v.as_i64()));
                    am.root_folder_id = Set(input.root_folder_id.map(|v| v.as_i64()));
                    am.monitored = Set(input.monitored);
                    am.search_on_add = Set(input.search_on_add);
                    am.min_rating = Set(input.min_rating);
                    am.min_year = Set(input.min_year);
                    am.max_items_per_sync = Set(input.max_items_per_sync);
                    am.sync_interval_minutes = Set(input.sync_interval_minutes);
                    am.request_user_id = Set(input.request_user_id.map(|u| u.to_string()));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    replace_list_tags_tx(tx, id.as_i64(), &validated_tag_ids).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            if let Some((grant_id, grant)) = claimed_provider_grant {
                self.restore_provider_grant(&grant_id, grant).await;
            }
            return Err(err);
        }

        self.get(id).await
    }

    pub async fn delete(&self, id: ImportListId) -> Result<(), CoreError> {
        self.delete_for_actor(id, None).await
    }

    /// Deletes a global import list after re-verifying live `system.settings` inside `write_tx`.
    pub async fn delete_for_actor(
        &self,
        id: ImportListId,
        actor: Option<&AuthPrincipal>,
    ) -> Result<(), CoreError> {
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let actor_is_scoped_key = actor.is_some_and(|a| {
            matches!(a.auth_method, AuthMethod::ApiKey { scoped: true })
        });
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(resolved) = resolve_actor_context_tx(
                        tx,
                        actor_id,
                        actor_perms.as_ref(),
                        actor_is_scoped_key,
                    )
                    .await?
                        && !resolved.permissions.contains("system.settings")
                    {
                        return Err(CoreError::Forbidden(
                            "Managing import lists requires 'system.settings' permission"
                                .to_string(),
                        ));
                    }
                    let res = import_lists::Entity::delete_many()
                        .filter(import_lists::Column::Id.eq(id.as_i64()))
                        .filter(import_lists::Column::OwnerUserId.is_null())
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
}

async fn replace_list_tags_tx(
    tx: &sea_orm::DatabaseTransaction,
    list_id: i64,
    validated_tag_ids: &[i64],
) -> Result<(), CoreError> {
    use sea_orm::QuerySelect;
    let mut desired: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for chunk in validated_tag_ids.chunks(500) {
        let found = tags::Entity::find()
            .filter(tags::Column::Id.is_in(chunk.iter().copied()))
            .all(tx)
            .await?;
        desired.extend(found.into_iter().map(|t| t.id));
    }
    let existing: std::collections::BTreeSet<i64> = import_list_tags::Entity::find()
        .select_only()
        .column(import_list_tags::Column::TagId)
        .filter(import_list_tags::Column::ImportListId.eq(list_id))
        .into_tuple::<i64>()
        .all(tx)
        .await?
        .into_iter()
        .collect();
    let removed: Vec<i64> = existing.difference(&desired).copied().collect();
    for chunk in removed.chunks(400) {
        import_list_tags::Entity::delete_many()
            .filter(import_list_tags::Column::ImportListId.eq(list_id))
            .filter(import_list_tags::Column::TagId.is_in(chunk.to_vec()))
            .exec(tx)
            .await?;
    }
    let added: Vec<i64> = desired.difference(&existing).copied().collect();
    for tid in added {
        let am = import_list_tags::ActiveModel {
            import_list_id: Set(list_id),
            tag_id: Set(tid),
        };
        import_list_tags::Entity::insert(am)
            .on_conflict(
                OnConflict::columns([
                    import_list_tags::Column::ImportListId,
                    import_list_tags::Column::TagId,
                ])
                .do_nothing()
                .to_owned(),
            )
            .exec(tx)
            .await?;
    }
    Ok(())
}
