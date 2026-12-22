//! Import list CRUD, provider validation, and secret encryption.
//!
//! Owns `import_lists` and `import_list_tags` mutations as well as provider testing/browsing.
//! Does *not* own `import_exclusions` (`targets::exclusions`), sync execution (`import_lists::sync`),
//! or Core auth tables (`iam/`).
//! Invariants: actor-scoped `create_for_actor` / `update_for_actor` enforce live-DB RBAC
//! (`system.settings`, `library.manage`, `queue.manage` for `search_on_add`, and Core
//! `IamService::validate_actor_delegates_to_user_tx` anti-escalation on `request_user_id`) so
//! import lists cannot amplify privileges (F-02).

use std::collections::HashMap;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{import_list_tags, import_lists, tags};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListProviderType, LibraryId,
    QualityProfileId, RootFolderId, TagId, UserId,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::{
    ImportListProviderClient, build_import_list_provider,
    validate_provider_config as validate_integration_provider_config,
};
use marquee_integrations::{ImportListProvider, MdbListSummary, TraktApiError};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
    sea_query::OnConflict,
};
use secrecy::zeroize::Zeroizing;
use secrecy::ExposeSecret;
use serde_json::Value;

use super::ImportListService;
use super::types::{
    CreateImportListInput, ImportListTestOutcome, ImportListView, UpdateImportListInput,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;
use crate::iam::{IamService, resolve_actor_context_tx};

pub(super) fn import_list_secret_aad(list_id: i64) -> String {
    format!("import_list:{list_id}:secret")
}

fn validate_provider_config(
    provider: ImportListProviderType,
    config: &Value,
) -> Result<(), CoreError> {
    validate_integration_provider_config(provider, config)
        .map_err(|e| CoreError::validation(e.to_string(), Some("config")))
}

fn validate_common_fields(
    name: &str,
    action: ImportListAction,
    max_items_per_sync: i32,
    sync_interval_minutes: i32,
    request_user_id: Option<UserId>,
) -> Result<String, CoreError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(CoreError::validation(
            "Import list name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    if !(1..=500).contains(&max_items_per_sync) {
        return Err(CoreError::validation(
            "max_items_per_sync must be between 1 and 500",
            Some("max_items_per_sync"),
        ));
    }
    if sync_interval_minutes < 60 {
        return Err(CoreError::validation(
            "sync_interval_minutes must be at least 60",
            Some("sync_interval_minutes"),
        ));
    }
    if action == ImportListAction::CreateRequest && request_user_id.is_none() {
        return Err(CoreError::validation(
            "request_user_id is required when action is create_request",
            Some("request_user_id"),
        ));
    }
    Ok(trimmed.to_string())
}

fn model_to_view(
    row: import_lists::Model,
    tag_ids: Vec<TagId>,
) -> Result<ImportListView, CoreError> {
    let provider = ImportListProviderType::from_str(&row.provider)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid provider in DB: {e}")))?;
    let action = ImportListAction::from_str(&row.action)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid action in DB: {e}")))?;
    let media_filter = ImportListMediaFilter::from_str(&row.media_filter)
        .map_err(|e| CoreError::Internal(anyhow::anyhow!("Invalid media_filter in DB: {e}")))?;
    let config = serde_json::from_str(&row.config_json).unwrap_or(Value::Object(Default::default()));
    let request_user_id = row
        .request_user_id
        .as_deref()
        .and_then(|s| UserId::from_str(s).ok());
    Ok(ImportListView {
        id: ImportListId::new(row.id),
        name: row.name,
        provider,
        enabled: row.enabled,
        action,
        media_filter,
        config,
        has_secret_override: row
            .secret_enc
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        show_on_discover: row.show_on_discover,
        discover_sort_order: row.discover_sort_order,
        target_library_id: row.target_library_id.map(LibraryId::new),
        quality_profile_id: row.quality_profile_id.map(QualityProfileId::new),
        root_folder_id: row.root_folder_id.map(RootFolderId::new),
        monitored: row.monitored,
        search_on_add: row.search_on_add,
        min_rating: row.min_rating,
        min_year: row.min_year,
        max_items_per_sync: row.max_items_per_sync,
        sync_interval_minutes: row.sync_interval_minutes,
        request_user_id,
        tag_ids,
        last_synced_at: row.last_synced_at.map(|t| t.with_timezone(&Utc)),
        last_sync_status: row.last_sync_status,
        last_sync_error: row.last_sync_error,
        last_item_count: row.last_item_count,
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

impl ImportListService {
    pub async fn list(&self) -> Result<Vec<ImportListView>, CoreError> {
        let conn = self.db.read().conn();
        let rows = import_lists::Entity::find()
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

    pub async fn get(&self, id: ImportListId) -> Result<ImportListView, CoreError> {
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
            input.request_user_id,
        )?;
        validate_provider_config(input.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config)
            .map_err(|e| CoreError::validation(format!("Invalid config JSON: {e}"), Some("config")))?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let grant_id_to_consume = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut claimed_grant = None;
        let secret_plain: Option<Zeroizing<String>> = if let Some(ref grant_id) = grant_id_to_consume
        {
            if input.provider != ImportListProviderType::Trakt {
                return Err(CoreError::validation(
                    "trakt_oauth_grant_id is only valid for Trakt import lists",
                    Some("trakt_oauth_grant_id"),
                ));
            }
            let (grant, secret) = self.claim_trakt_grant_secret(grant_id, actor_id).await?;
            claimed_grant = Some((grant_id.clone(), grant));
            Some(secret)
        } else {
            input
                .secret_override
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(Zeroizing::new)
        };
        let tag_ids = input.tag_ids.clone();

        let created_id = match self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    validate_import_list_actor_and_target_tx(
                        tx,
                        actor_id,
                        actor_perms.as_ref(),
                        input.action,
                        input.search_on_add,
                        input.request_user_id,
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
                    replace_list_tags_tx(tx, inserted.id, &tag_ids).await?;
                    Ok::<i64, CoreError>(inserted.id)
                })
            })
            .await
        {
            Ok(id) => id,
            Err(err) => {
                if let Some((grant_id, grant)) = claimed_grant {
                    self.restore_trakt_grant(&grant_id, grant).await;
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
            input.request_user_id,
        )?;
        validate_provider_config(existing.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config)
            .map_err(|e| CoreError::validation(format!("Invalid config JSON: {e}"), Some("config")))?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let grant_id_to_consume = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut claimed_grant = None;
        let secret_override: Option<Zeroizing<String>> =
            if let Some(ref grant_id) = grant_id_to_consume {
                if existing.provider != ImportListProviderType::Trakt {
                    return Err(CoreError::validation(
                        "trakt_oauth_grant_id is only valid for Trakt import lists",
                        Some("trakt_oauth_grant_id"),
                    ));
                }
                let (grant, secret) = self.claim_trakt_grant_secret(grant_id, actor_id).await?;
                claimed_grant = Some((grant_id.clone(), grant));
                Some(secret)
            } else {
                input.secret_override.map(Zeroizing::new)
            };
        let tag_ids = input.tag_ids.clone();

        if let Err(err) = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    validate_import_list_actor_and_target_tx(
                        tx,
                        actor_id,
                        actor_perms.as_ref(),
                        input.action,
                        input.search_on_add,
                        input.request_user_id,
                    )
                    .await?;
                    let row = import_lists::Entity::find_by_id(id.as_i64())
                        .one(tx)
                        .await?
                        .ok_or_else(|| CoreError::NotFound(format!("Import list {} not found", id.as_i64())))?;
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
                    am.show_on_discover = Set(input.show_on_discover);
                    am.discover_sort_order = Set(input.discover_sort_order);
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
                    replace_list_tags_tx(tx, id.as_i64(), &tag_ids).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            if let Some((grant_id, grant)) = claimed_grant {
                self.restore_trakt_grant(&grant_id, grant).await;
            }
            return Err(err);
        }

        self.get(id).await
    }

    pub async fn delete(&self, id: ImportListId) -> Result<(), CoreError> {
        let deleted = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let res = import_lists::Entity::delete_by_id(id.as_i64())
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

    pub async fn test_list(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
    ) -> Result<ImportListTestOutcome, CoreError> {
        self.test_list_for_actor(provider, config, override_secret, None, saved_list_id, None)
            .await
    }

    pub async fn test_list_for_actor(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        trakt_oauth_grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        actor_user_id: Option<UserId>,
    ) -> Result<ImportListTestOutcome, CoreError> {
        validate_provider_config(provider, config)?;
        let clean_gid = trakt_oauth_grant_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_explicit_override = override_secret
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if clean_gid.is_some() && provider != ImportListProviderType::Trakt {
            return Err(CoreError::validation(
                "trakt_oauth_grant_id is only valid for Trakt import lists",
                Some("trakt_oauth_grant_id"),
            ));
        }
        // Only persist refreshed tokens back to `saved_list_id` when the secret actually came from
        // `saved_list_id` (never when testing an unsaved `grant_id` or manual override).
        let (effective_key, persist_list_id) = if let Some(gid) = clean_gid {
            (
                Some(self.resolve_trakt_grant_secret(gid, actor_user_id).await?),
                None,
            )
        } else if has_explicit_override {
            (
                self.resolve_list_secret(override_secret, None)
                    .await?
                    .map(Zeroizing::new),
                None,
            )
        } else {
            (
                self.resolve_list_secret(None, saved_list_id)
                    .await?
                    .map(Zeroizing::new),
                saved_list_id,
            )
        };
        let provider_impl = self
            .build_provider(
                provider,
                config,
                effective_key.as_deref().map(String::as_str),
                persist_list_id,
                clean_gid,
                false,
            )
            .await?;
        let items = match provider_impl.fetch_items(5).await {
            Ok(items) => items,
            Err(e)
                if provider == ImportListProviderType::Trakt
                    && effective_key.is_some()
                    && e.downcast_ref::<TraktApiError>()
                        .is_some_and(TraktApiError::is_unauthorized) =>
            {
                let retry_key = if let Some(gid) = clean_gid {
                    Some(self.resolve_trakt_grant_secret(gid, actor_user_id).await?)
                } else {
                    self.resolve_list_secret(override_secret, persist_list_id)
                        .await?
                        .map(Zeroizing::new)
                };
                let refreshed = self
                    .build_provider(
                        provider,
                        config,
                        retry_key.as_deref().map(String::as_str),
                        persist_list_id,
                        clean_gid,
                        true,
                    )
                    .await?;
                refreshed
                    .fetch_items(5)
                    .await
                    .map_err(|retry_err| {
                        CoreError::External(redact_secrets_in_text(&retry_err.to_string()))
                    })?
            }
            Err(e) => {
                return Err(CoreError::External(redact_secrets_in_text(&e.to_string())));
            }
        };
        let sample_titles = items
            .iter()
            .take(5)
            .map(|i| match i.year {
                Some(y) => format!("{} ({y})", i.title),
                None => i.title.clone(),
            })
            .collect();
        Ok(ImportListTestOutcome {
            ok: true,
            fetched_count: items.len(),
            sample_titles,
        })
    }

    pub async fn browse_mdblist_lists(
        &self,
        scope: &str,
    ) -> Result<Vec<MdbListSummary>, CoreError> {
        let client = self.settings.mdblist_client().await?;
        let res = match scope.trim().to_ascii_lowercase().as_str() {
            "user" | "mine" => client.list_user_lists().await,
            "top" | "popular" => client.list_top_lists().await,
            other => {
                return Err(CoreError::validation(
                    format!("Unsupported MDBList browse scope '{other}' (expected 'user' or 'top')"),
                    Some("scope"),
                ));
            }
        };
        res.map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub(super) async fn resolve_list_secret(
        &self,
        override_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
    ) -> Result<Option<String>, CoreError> {
        if let Some(raw) = override_secret.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(Some(raw.to_string()));
        }
        if let Some(lid) = saved_list_id
            && let Some(row) = import_lists::Entity::find_by_id(lid.as_i64())
                .one(self.db.read().conn())
                .await?
            && let Some(enc) = row.secret_enc.as_deref().filter(|s| !s.trim().is_empty())
        {
            let aad = import_list_secret_aad(lid.as_i64());
            let decrypted = self
                .secret_key
                .decrypt_with_aad(enc, aad.as_bytes())
                .map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Decrypt import list secret failed: {e}"))
                })?;
            return Ok(Some(decrypted.expose_secret().to_string()));
        }
        Ok(None)
    }

    pub(super) async fn build_provider(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_oauth_refresh: bool,
    ) -> Result<Box<dyn ImportListProvider>, CoreError> {
        let client = match provider {
            ImportListProviderType::MdbList => ImportListProviderClient::MdbList(
                self.settings.mdblist_client_with_key(override_secret).await?,
            ),
            ImportListProviderType::Trakt => {
                let trakt_client = self.settings.trakt_client().await?;
                let access_token = self
                    .resolve_trakt_access_token(
                        &trakt_client,
                        override_secret,
                        saved_list_id,
                        grant_id,
                        force_oauth_refresh,
                    )
                    .await?;
                ImportListProviderClient::Trakt {
                    client: trakt_client,
                    access_token,
                }
            }
        };
        build_import_list_provider(provider, config, client)
            .map_err(|e| CoreError::validation(e.to_string(), Some("config")))
    }
}

/// Validate import-list RBAC invariants inside `write_tx` (F-02):
/// - Acting principal (when present) must hold live `system.settings` (plus `library.manage` and
///   optional `queue.manage` for `AddToLibrary`, or `requests.create`/`requests.manage` for
///   `CreateRequest`).
/// - Whenever `request_user_id` is set, delegates to Core
///   `IamService::validate_actor_delegates_to_user_tx` so disabled targets, missing target
///   permissions, cross-user impersonation, and scoped API key self-escalation are all blocked.
async fn validate_import_list_actor_and_target_tx(
    tx: &DatabaseTransaction,
    actor_id: Option<UserId>,
    actor_perms_cap: Option<&std::collections::BTreeSet<String>>,
    action: ImportListAction,
    search_on_add: bool,
    request_user_id: Option<UserId>,
) -> Result<(), CoreError> {
    let resolved_actor = resolve_actor_context_tx(tx, actor_id, actor_perms_cap).await?;
    if let Some(ref actor) = resolved_actor {
        if !actor.permissions.contains("system.settings") {
            return Err(CoreError::Forbidden(
                "Managing import lists requires 'system.settings' permission".to_string(),
            ));
        }
        if action == ImportListAction::AddToLibrary {
            if !actor.permissions.contains("library.manage") {
                return Err(CoreError::Forbidden(
                    "Import lists that add items directly to a library require 'library.manage' permission"
                        .to_string(),
                ));
            }
            if search_on_add && !actor.permissions.contains("queue.manage") {
                return Err(CoreError::Forbidden(
                    "Enabling search_on_add on an import list requires 'queue.manage' permission"
                        .to_string(),
                ));
            }
        }
        if action == ImportListAction::CreateRequest
            && !actor.permissions.contains("requests.create")
            && !actor.permissions.contains("requests.manage")
        {
            return Err(CoreError::Forbidden(
                "Import lists that submit media requests require 'requests.create' or 'requests.manage' permission"
                    .to_string(),
            ));
        }
    }

    if let Some(target_uid) = request_user_id {
        let target_required: &[&str] = if action == ImportListAction::CreateRequest {
            &["requests.create", "requests.manage"]
        } else {
            &[]
        };
        IamService::validate_actor_delegates_to_user_tx(
            tx,
            actor_id,
            actor_perms_cap,
            target_uid,
            target_required,
            "Configured request_user_id does not hold 'requests.create' or 'requests.manage' permission",
            &["system.users", "requests.manage"],
        )
        .await?;
    }

    Ok(())
}

async fn replace_list_tags_tx(
    tx: &sea_orm::DatabaseTransaction,
    list_id: i64,
    tag_ids: &[TagId],
) -> Result<(), CoreError> {
    import_list_tags::Entity::delete_many()
        .filter(import_list_tags::Column::ImportListId.eq(list_id))
        .exec(tx)
        .await?;
    if tag_ids.is_empty() {
        return Ok(());
    }
    let raw_ids: Vec<i64> = tag_ids.iter().map(|t| t.as_i64()).collect();
    let existing: Vec<i64> = tags::Entity::find()
        .filter(tags::Column::Id.is_in(raw_ids))
        .all(tx)
        .await?
        .into_iter()
        .map(|t| t.id)
        .collect();
    for tid in existing {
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
