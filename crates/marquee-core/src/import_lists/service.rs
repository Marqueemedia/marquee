//! Import list CRUD, provider testing/browsing, and secret encryption.
//!
//! Owns `import_lists` and `import_list_tags` mutations as well as provider testing/browsing.
//! Does *not* own `import_exclusions` (`targets::exclusions`), sync execution (`import_lists::sync`),
//! input/secret/RBAC validation (`import_lists::validation`), or Core auth tables (`iam/`).
//! Invariants: actor-scoped `create_for_actor` / `update_for_actor` enforce live-DB RBAC and
//! anti-exfiltration saved-secret origin/mode guards inside `write_tx`.

use std::collections::HashMap;

use chrono::Utc;
use marquee_db::entities::{import_list_tags, import_lists, tags};
use marquee_domain::{ImportListId, ImportListProviderType, TagId, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::{ImportListProviderClient, build_import_list_provider};
use marquee_integrations::metadata::TmdbV4UserClient;
use marquee_integrations::{ImportListProvider, MdbListSummary, TraktApiError};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set,
    sea_query::OnConflict,
};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use super::ImportListService;
use super::oauth::TmdbV4StoredSecret;
use super::types::{
    CreateImportListInput, ImportListTestOutcome, ImportListView, UpdateImportListInput,
    model_to_view,
};
pub(super) use super::validation::{import_list_secret_aad, scrub_secret_message};
use super::validation::{
    ensure_saved_secret_reuse_safe, validate_common_fields,
    validate_import_list_actor_and_target_tx, validate_provider_config, validate_provider_secret,
};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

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
        let trakt_grant_id = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let unified_grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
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
        let mut claimed_trakt_grant = None;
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
            let (grant, secret) = self.claim_trakt_grant_secret(grant_id, actor_id).await?;
            claimed_trakt_grant = Some((grant_id.clone(), grant));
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
                if let Some((grant_id, grant)) = claimed_trakt_grant {
                    self.restore_trakt_grant(&grant_id, grant).await;
                }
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
            input.request_user_id,
        )?;
        validate_provider_config(existing.provider, &input.config)?;
        let config_json = serde_json::to_string(&input.config)
            .map_err(|e| CoreError::validation(format!("Invalid config JSON: {e}"), Some("config")))?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let actor_id = actor.map(|a| a.user_id);
        let actor_perms = actor.map(|a| a.permissions.clone());
        let clear_secret_flag = input.clear_secret.unwrap_or(false);
        let trakt_grant_id = input
            .trakt_oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let unified_grant_id = input
            .oauth_grant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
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
        let mut claimed_trakt_grant = None;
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
            let (grant, secret) = self.claim_trakt_grant_secret(grant_id, actor_id).await?;
            claimed_trakt_grant = Some((grant_id.clone(), grant));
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
            if let Some((grant_id, grant)) = claimed_trakt_grant {
                self.restore_trakt_grant(&grant_id, grant).await;
            }
            if let Some((grant_id, grant)) = claimed_provider_grant {
                self.restore_provider_grant(&grant_id, grant).await;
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
        self.test_list_for_actor(
            provider,
            config,
            override_secret,
            None,
            saved_list_id,
            false,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn test_list_for_actor(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        trakt_oauth_grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        clear_secret: bool,
        actor_user_id: Option<UserId>,
    ) -> Result<ImportListTestOutcome, CoreError> {
        validate_provider_config(provider, config)?;
        let clean_gid = trakt_oauth_grant_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_explicit_override = override_secret
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let explicit_clear = clear_secret || override_secret.is_some_and(|s| s.trim().is_empty());
        if clear_secret && (has_explicit_override || clean_gid.is_some()) {
            return Err(CoreError::validation(
                "Cannot provide a secret override while clear_secret is true",
                Some("secret_override"),
            ));
        }
        if clean_gid.is_some() && (has_explicit_override || explicit_clear) {
            return Err(CoreError::validation(
                "Cannot combine trakt_oauth_grant_id with secret_override",
                Some("secret_override"),
            ));
        }
        if clean_gid.is_some()
            && provider != ImportListProviderType::Trakt
            && self.provider_oauth_grants.get(clean_gid.unwrap_or_default()).await.is_none()
        {
            return Err(CoreError::validation(
                "OAuth authorization expired or invalid for this provider; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        }
        if has_explicit_override
            && let Some(raw) = override_secret
        {
            validate_provider_secret(provider, config, raw)?;
        }
        // Only persist refreshed tokens back to `saved_list_id` when the secret actually came from
        // `saved_list_id` (never when testing an unsaved `grant_id`, manual override, or cleared secret).
        let (effective_key, persist_list_id) = if explicit_clear {
            (None, None)
        } else if let Some(gid) = clean_gid {
            let resolved = if self.provider_oauth_grants.get(gid).await.is_some() {
                self.resolve_provider_grant_secret(gid, provider, actor_user_id)
                    .await?
            } else {
                self.resolve_trakt_grant_secret(gid, actor_user_id).await?
            };
            (Some(resolved), None)
        } else if has_explicit_override {
            (
                self.resolve_list_secret(override_secret, None, Some(provider))
                    .await?,
                None,
            )
        } else if let Some(lid) = saved_list_id {
            let saved_secret = self
                .resolve_saved_secret_for_test(provider, config, lid)
                .await?;
            (saved_secret, Some(lid))
        } else {
            (None, None)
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
                    let resolved = if self.provider_oauth_grants.get(gid).await.is_some() {
                        self.resolve_provider_grant_secret(gid, provider, actor_user_id)
                            .await?
                    } else {
                        self.resolve_trakt_grant_secret(gid, actor_user_id).await?
                    };
                    Some(resolved)
                } else {
                    self.resolve_list_secret(override_secret, persist_list_id, Some(provider))
                        .await?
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
                        CoreError::External(scrub_secret_message(
                            &retry_err.to_string(),
                            retry_key.as_deref().map(String::as_str),
                        ))
                    })?
            }
            Err(e) => {
                return Err(CoreError::External(scrub_secret_message(
                    &e.to_string(),
                    effective_key.as_deref().map(String::as_str),
                )));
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

    async fn resolve_saved_secret_for_test(
        &self,
        requested_provider: ImportListProviderType,
        requested_config: &Value,
        saved_list_id: ImportListId,
    ) -> Result<Option<Zeroizing<String>>, CoreError> {
        let row = import_lists::Entity::find_by_id(saved_list_id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Import list {} not found", saved_list_id.as_i64()))
            })?;
        ensure_saved_secret_reuse_safe(requested_provider, &row, requested_config)?;
        let Some(enc) = row.secret_enc.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let aad = import_list_secret_aad(saved_list_id.as_i64());
        let decrypted = self
            .secret_key
            .decrypt_with_aad(enc, aad.as_bytes())
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Decrypt import list secret failed: {e}"))
            })?;
        Ok(Some(Zeroizing::new(decrypted.expose_secret().to_string())))
    }

    pub(super) async fn resolve_list_secret(
        &self,
        override_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        expected_provider: Option<ImportListProviderType>,
    ) -> Result<Option<Zeroizing<String>>, CoreError> {
        if let Some(raw) = override_secret.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(Some(Zeroizing::new(raw.to_string())));
        }
        if let Some(lid) = saved_list_id {
            let row = import_lists::Entity::find_by_id(lid.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Import list {} not found", lid.as_i64()))
                })?;
            if let Some(expected) = expected_provider
                && row.provider != expected.as_str()
            {
                return Err(CoreError::validation(
                    format!(
                        "Saved import list {} belongs to provider '{}', not '{}'",
                        lid.as_i64(),
                        row.provider,
                        expected.as_str()
                    ),
                    Some("saved_list_id"),
                ));
            }
            if let Some(enc) = row.secret_enc.as_deref().filter(|s| !s.trim().is_empty()) {
                let aad = import_list_secret_aad(lid.as_i64());
                let decrypted = self
                    .secret_key
                    .decrypt_with_aad(enc, aad.as_bytes())
                    .map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!(
                            "Decrypt import list secret failed: {e}"
                        ))
                    })?;
                return Ok(Some(Zeroizing::new(decrypted.expose_secret().to_string())));
            }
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
        let clean_secret = override_secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string()));
        let client = match provider {
            ImportListProviderType::MdbList => {
                // If an OAuth token bundle is stored in `secret_enc`, proactively refresh it via relay.
                let effective_mdb_secret = if override_secret
                    .map(str::trim)
                    .is_some_and(|s| s.starts_with('{'))
                {
                    self.resolve_refreshable_oauth_token(
                        ImportListProviderType::MdbList,
                        override_secret,
                        saved_list_id,
                        grant_id,
                        force_oauth_refresh,
                    )
                    .await?
                    .map(|tok| {
                        serde_json::json!({ "access_token": tok.expose_secret() }).to_string()
                    })
                } else {
                    override_secret.map(str::to_string)
                };
                ImportListProviderClient::MdbList(
                    self.settings
                        .mdblist_client_with_key(effective_mdb_secret.as_deref())
                        .await?,
                )
            }
            ImportListProviderType::Trakt => {
                let trakt_client = self.resolve_trakt_client(override_secret).await?;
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
            ImportListProviderType::Tmdb => {
                let tmdb_client = self.settings.tmdb_client().await?;
                let v4_client = if let Some(raw) =
                    override_secret.map(str::trim).filter(|s| !s.is_empty())
                {
                    let parsed = if raw.starts_with('{') {
                        serde_json::from_str::<TmdbV4StoredSecret>(raw)
                            .ok()
                            .map(|s| (s.access_token, s.account_id))
                    } else {
                        let acct = config
                            .get("account_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        Some((raw.to_string(), acct))
                    };
                    match parsed.filter(|(t, a)| !t.trim().is_empty() && !a.trim().is_empty()) {
                        Some((tok, acct)) => Some(
                            TmdbV4UserClient::new(
                                self.http.clone(),
                                "",
                                SecretString::from(tok),
                                acct,
                            )
                            .map(|c| c.with_resilience(self.http_resilience.clone()))
                            .map_err(|e| {
                                CoreError::validation(e.to_string(), Some("secret_override"))
                            })?,
                        ),
                        None => None,
                    }
                } else {
                    None
                };
                ImportListProviderClient::Tmdb {
                    client: Box::new(tmdb_client),
                    v4_client: v4_client.map(Box::new),
                }
            }
            ImportListProviderType::Plex => {
                let client_identifier = self.settings.instance_client_id().await?;
                ImportListProviderClient::Plex {
                    http: self.http.clone(),
                    resilience: self.http_resilience.clone(),
                    client_identifier,
                    secret: clean_secret,
                    discover_base_url: self.plex_discover_base_url.clone(),
                }
            }
            ImportListProviderType::Letterboxd => ImportListProviderClient::Letterboxd {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
            },
            ImportListProviderType::CustomJson => ImportListProviderClient::CustomJson {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
                auth_header_value: clean_secret,
            },
            ImportListProviderType::CustomRss => ImportListProviderClient::CustomRss {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
                auth_header_value: clean_secret,
            },
            ImportListProviderType::Simkl => ImportListProviderClient::Simkl {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
                access_token: clean_secret,
                base_url: None,
            },
            ImportListProviderType::AniList => ImportListProviderClient::AniList {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
                access_token: clean_secret,
                base_url: None,
            },
            ImportListProviderType::MyAnimeList => {
                let access_token = self
                    .resolve_refreshable_oauth_token(
                        ImportListProviderType::MyAnimeList,
                        override_secret,
                        saved_list_id,
                        grant_id,
                        force_oauth_refresh,
                    )
                    .await?;
                ImportListProviderClient::MyAnimeList {
                    http: self.http.clone(),
                    resilience: self.http_resilience.clone(),
                    access_token,
                    base_url: None,
                }
            }
        };
        build_import_list_provider(provider, config, client)
            .map_err(|e| CoreError::validation(e.to_string(), Some("config")))
    }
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
