//! Runtime Import List provider construction, secret resolution, testing, and MDBList browsing.
//!
//! Owns `test_list*`, `browse_mdblist_lists*`, `resolve_list_secret*`,
//! `read_list_secret_and_ciphertext`, and `build_provider`. Does *not* own CRUD (`service.rs`),
//! OAuth start/poll (`oauth/`), or sync execution (`sync/`).
//! Invariants: external HTTP runs outside write TXs; user-pasted `secret_override` strings never
//! trigger OAuth bundle parsing or relay refreshes; personal lists block arbitrary URL feeds.

use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::lists::{ImportListProviderClient, build_import_list_provider};
use marquee_integrations::metadata::TmdbV4UserClient;
use marquee_integrations::{ImportListProvider, MdbListApiError, MdbListSummary};
use sea_orm::EntityTrait;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;

use super::ImportListService;
use super::oauth::{SimklStoredSecret, TmdbV4StoredSecret, is_oauth_unauthorized_error};
use super::types::{ImportListTestOutcome, ListOwnerScope};
use super::validation::{
    ensure_saved_secret_reuse_safe, import_list_secret_aad, scrub_secret_message,
    validate_oauth_handle, validate_provider_config, validate_provider_secret,
};
use crate::error::CoreError;

/// Provenance of a raw secret passed into [`ImportListService::build_provider`].
///
/// Only `SavedOrGrant` secrets may be parsed as internal OAuth token bundles or trigger
/// authenticated Metadata Relay refresh-token exchanges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SecretSource {
    None,
    ManualOverride,
    SavedOrGrant,
}

impl ImportListService {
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
        self.test_list_scoped(
            provider,
            config,
            override_secret,
            trakt_oauth_grant_id,
            saved_list_id,
            clear_secret,
            actor_user_id,
            ListOwnerScope::GlobalOnly,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn test_personal_list(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        oauth_grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        clear_secret: bool,
        actor_user_id: UserId,
    ) -> Result<ImportListTestOutcome, CoreError> {
        super::personal::reject_personal_arbitrary_feed(provider)?;
        self.test_list_scoped(
            provider,
            config,
            override_secret,
            oauth_grant_id,
            saved_list_id,
            clear_secret,
            Some(actor_user_id),
            ListOwnerScope::OwnedBy(actor_user_id),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn test_list_scoped(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        trakt_oauth_grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        clear_secret: bool,
        actor_user_id: Option<UserId>,
        scope: ListOwnerScope,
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
        if let Some(gid) = clean_gid {
            let _ = validate_oauth_handle(gid, "oauth_grant_id")?;
            if self.provider_oauth_grants.get(gid).await.is_none() {
                return Err(CoreError::validation(
                    "OAuth authorization expired or invalid for this provider; please reconnect and try again",
                    Some("oauth_grant_id"),
                ));
            }
        }
        if has_explicit_override
            && let Some(raw) = override_secret
        {
            validate_provider_secret(provider, config, raw)?;
        }
        // Only persist refreshed tokens back to `saved_list_id` when the secret actually came from
        // `saved_list_id`, and only treat JSON as a refreshable OAuth bundle for SavedOrGrant.
        let (effective_key, persist_list_id, secret_source) = if explicit_clear {
            (None, None, SecretSource::None)
        } else if let Some(gid) = clean_gid {
            let resolved = self
                .resolve_provider_grant_secret(gid, provider, actor_user_id)
                .await?;
            (Some(resolved), None, SecretSource::SavedOrGrant)
        } else if has_explicit_override {
            (
                self.resolve_list_secret(override_secret, None, Some(provider))
                    .await?,
                None,
                SecretSource::ManualOverride,
            )
        } else if let Some(lid) = saved_list_id {
            let saved_secret = self
                .resolve_saved_secret_for_test_scoped(provider, config, lid, scope)
                .await?;
            let src = if saved_secret.is_some() {
                SecretSource::SavedOrGrant
            } else {
                SecretSource::None
            };
            (saved_secret, Some(lid), src)
        } else {
            (None, None, SecretSource::None)
        };
        let allow_global_mdblist_fallback = scope == ListOwnerScope::GlobalOnly;
        let provider_impl = self
            .build_provider(
                provider,
                config,
                effective_key.as_deref().map(String::as_str),
                secret_source,
                persist_list_id,
                clean_gid,
                false,
                allow_global_mdblist_fallback,
            )
            .await?;
        let items = match provider_impl.fetch_items(5).await {
            Ok(res) => res.items,
            Err(e)
                if secret_source == SecretSource::SavedOrGrant
                    && effective_key.is_some()
                    && is_oauth_unauthorized_error(provider, &e) =>
            {
                let retry_key = if let Some(gid) = clean_gid {
                    Some(
                        self.resolve_provider_grant_secret(gid, provider, actor_user_id)
                            .await?,
                    )
                } else {
                    self.resolve_list_secret_scoped(
                        None,
                        persist_list_id,
                        Some(provider),
                        Some(scope),
                    )
                    .await?
                };
                let refreshed = self
                    .build_provider(
                        provider,
                        config,
                        retry_key.as_deref().map(String::as_str),
                        SecretSource::SavedOrGrant,
                        persist_list_id,
                        clean_gid,
                        true,
                        allow_global_mdblist_fallback,
                    )
                    .await?;
                refreshed
                    .fetch_items(5)
                    .await
                    .map(|res| res.items)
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

    /// Browses MDBList user or top public lists using (in priority order) an actor-bound
    /// `grant_id`, a pasted `secret_override`, a `saved_list_id`'s encrypted secret, or the
    /// legacy global Metadata MDBList API key. Automatically refreshes OAuth bundles once on 401.
    pub async fn browse_mdblist_lists(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        secret_override: Option<&str>,
    ) -> Result<Vec<MdbListSummary>, CoreError> {
        self.browse_mdblist_lists_scoped(
            scope,
            actor_user_id,
            grant_id,
            saved_list_id,
            secret_override,
            ListOwnerScope::GlobalOnly,
        )
        .await
    }

    pub async fn browse_personal_mdblist_lists(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        secret_override: Option<&str>,
    ) -> Result<Vec<MdbListSummary>, CoreError> {
        self.browse_mdblist_lists_scoped(
            scope,
            actor_user_id,
            grant_id,
            saved_list_id,
            secret_override,
            ListOwnerScope::OwnedBy(actor_user_id),
        )
        .await
    }

    async fn browse_mdblist_lists_scoped(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        secret_override: Option<&str>,
        owner_scope: ListOwnerScope,
    ) -> Result<Vec<MdbListSummary>, CoreError> {
        let normalized_scope = scope.trim().to_ascii_lowercase();
        if !matches!(normalized_scope.as_str(), "user" | "mine" | "top" | "popular") {
            return Err(CoreError::validation(
                format!("Unsupported MDBList browse scope '{scope}' (expected 'user' or 'top')"),
                Some("scope"),
            ));
        }

        let clean_gid = grant_id.map(str::trim).filter(|s| !s.is_empty());
        let clean_override = secret_override.map(str::trim).filter(|s| !s.is_empty());
        if let Some(ov) = clean_override {
            validate_provider_secret(ImportListProviderType::MdbList, &serde_json::json!({}), ov)?;
        }
        let (raw_secret, persist_list_id, secret_source) = if let Some(gid) = clean_gid {
            let resolved = self
                .resolve_provider_grant_secret(
                    gid,
                    ImportListProviderType::MdbList,
                    Some(actor_user_id),
                )
                .await?;
            (Some(resolved), None, SecretSource::SavedOrGrant)
        } else if let Some(ov) = clean_override {
            (
                Some(Zeroizing::new(ov.to_string())),
                None,
                SecretSource::ManualOverride,
            )
        } else if let Some(lid) = saved_list_id {
            let saved = self
                .resolve_list_secret_scoped(
                    None,
                    Some(lid),
                    Some(ImportListProviderType::MdbList),
                    Some(owner_scope),
                )
                .await?;
            let src = if saved.is_some() {
                SecretSource::SavedOrGrant
            } else {
                SecretSource::None
            };
            (saved, Some(lid), src)
        } else {
            (None, None, SecretSource::None)
        };

        if matches!(owner_scope, ListOwnerScope::OwnedBy(_)) && raw_secret.is_none() {
            return Err(CoreError::validation(
                "Personal MDBList lists require connecting via OAuth or entering your personal MDBList API key",
                Some("secret_override"),
            ));
        }

        // Never treat user-pasted `secret_override` strings as refreshable OAuth token bundles.
        let is_oauth_bundle = secret_source == SecretSource::SavedOrGrant
            && raw_secret
                .as_deref()
                .map(String::as_str)
                .map(str::trim)
                .is_some_and(|s| s.starts_with('{'));

        let build_client = |raw: Option<Zeroizing<String>>, force_refresh: bool| async move {
            let effective_key = if is_oauth_bundle {
                self.resolve_refreshable_oauth_token(
                    ImportListProviderType::MdbList,
                    raw.as_deref().map(String::as_str),
                    persist_list_id,
                    clean_gid,
                    force_refresh,
                )
                .await?
                .map(|tok| serde_json::json!({ "access_token": tok.expose_secret() }).to_string())
            } else {
                raw.map(|s| s.as_str().to_string())
            };
            self.settings
                .mdblist_client_with_key(effective_key.as_deref())
                .await
        };

        let fetch_summaries = |client: marquee_integrations::MdbListClient| {
            let is_user = matches!(normalized_scope.as_str(), "user" | "mine");
            async move {
                if is_user {
                    client.list_user_lists().await
                } else {
                    client.list_top_lists().await
                }
            }
        };

        let client = build_client(raw_secret.clone(), false).await?;
        match fetch_summaries(client).await {
            Ok(items) => Ok(items),
            Err(err)
                if is_oauth_bundle
                    && err
                        .downcast_ref::<MdbListApiError>()
                        .is_some_and(MdbListApiError::is_unauthorized) =>
            {
                let retry_secret = if let Some(gid) = clean_gid {
                    Some(
                        self.resolve_provider_grant_secret(
                            gid,
                            ImportListProviderType::MdbList,
                            Some(actor_user_id),
                        )
                        .await?,
                    )
                } else if let Some(lid) = persist_list_id {
                    self.resolve_list_secret_scoped(
                        None,
                        Some(lid),
                        Some(ImportListProviderType::MdbList),
                        Some(owner_scope),
                    )
                    .await?
                } else {
                    raw_secret.clone()
                };
                let refreshed_client = build_client(retry_secret.clone(), true).await?;
                fetch_summaries(refreshed_client).await.map_err(|e| {
                    CoreError::External(scrub_secret_message(
                        &e.to_string(),
                        retry_secret.as_deref().map(String::as_str),
                    ))
                })
            }
            Err(err) => Err(CoreError::External(scrub_secret_message(
                &err.to_string(),
                raw_secret.as_deref().map(String::as_str),
            ))),
        }
    }

    async fn resolve_saved_secret_for_test_scoped(
        &self,
        requested_provider: ImportListProviderType,
        requested_config: &Value,
        saved_list_id: ImportListId,
        scope: ListOwnerScope,
    ) -> Result<Option<Zeroizing<String>>, CoreError> {
        let row = import_lists::Entity::find_by_id(saved_list_id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Import list {} not found", saved_list_id.as_i64()))
            })?;
        if !scope.matches(row.owner_user_id.as_deref()) {
            return Err(CoreError::NotFound(format!(
                "Import list {} not found",
                saved_list_id.as_i64()
            )));
        }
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
        self.resolve_list_secret_scoped(override_secret, saved_list_id, expected_provider, None)
            .await
    }

    pub(super) async fn resolve_list_secret_scoped(
        &self,
        override_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        expected_provider: Option<ImportListProviderType>,
        scope: Option<ListOwnerScope>,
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
            if let Some(s) = scope
                && !s.matches(row.owner_user_id.as_deref())
            {
                return Err(CoreError::NotFound(format!(
                    "Import list {} not found",
                    lid.as_i64()
                )));
            }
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

    /// Reads both the stored ciphertext (for CAS updates during OAuth refresh) and the
    /// decrypted plaintext secret for `list_id`.
    pub(super) async fn read_list_secret_and_ciphertext(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
    ) -> Result<(Option<String>, Option<Zeroizing<String>>), CoreError> {
        let row = import_lists::Entity::find_by_id(list_id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Import list {} not found", list_id.as_i64()))
            })?;
        if row.provider != expected_provider.as_str() {
            return Err(CoreError::validation(
                format!(
                    "Saved import list {} belongs to provider '{}', not '{}'",
                    list_id.as_i64(),
                    row.provider,
                    expected_provider.as_str()
                ),
                Some("saved_list_id"),
            ));
        }
        let Some(enc) = row.secret_enc.filter(|s| !s.trim().is_empty()) else {
            return Ok((None, None));
        };
        let aad = import_list_secret_aad(list_id.as_i64());
        let decrypted = self
            .secret_key
            .decrypt_with_aad(&enc, aad.as_bytes())
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Decrypt import list secret failed: {e}"))
            })?;
        Ok((
            Some(enc),
            Some(Zeroizing::new(decrypted.expose_secret().to_string())),
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn build_provider(
        &self,
        provider: ImportListProviderType,
        config: &Value,
        override_secret: Option<&str>,
        secret_source: SecretSource,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_oauth_refresh: bool,
        allow_global_mdblist_fallback: bool,
    ) -> Result<Box<dyn ImportListProvider>, CoreError> {
        let allow_oauth_refresh = secret_source == SecretSource::SavedOrGrant;
        let clean_secret = override_secret
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string()));
        let client = match provider {
            ImportListProviderType::MdbList => {
                if !allow_global_mdblist_fallback && clean_secret.is_none() {
                    return Err(CoreError::validation(
                        "Personal MDBList lists require connecting via OAuth or entering your personal MDBList API key",
                        Some("secret_override"),
                    ));
                }
                // Only parse JSON / invoke relay refresh for server-side SavedOrGrant secrets.
                let effective_mdb_secret = if allow_oauth_refresh
                    && override_secret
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
                let trakt_client = self
                    .resolve_trakt_client(allow_oauth_refresh.then_some(override_secret).flatten())
                    .await?;
                let access_token = self
                    .resolve_trakt_access_token(
                        &trakt_client,
                        override_secret,
                        saved_list_id,
                        grant_id,
                        force_oauth_refresh,
                        allow_oauth_refresh,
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
            ImportListProviderType::Simkl => {
                let (access_token, client_id) = match override_secret
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(raw) if raw.starts_with('{') => {
                        if let Ok(stored) = serde_json::from_str::<SimklStoredSecret>(raw) {
                            (
                                Some(SecretString::from(stored.access_token)),
                                stored
                                    .client_id
                                    .map(|c| c.trim().to_string())
                                    .filter(|c| !c.is_empty())
                                    .map(SecretString::from),
                            )
                        } else {
                            (clean_secret, None)
                        }
                    }
                    _ => (clean_secret, None),
                };
                ImportListProviderClient::Simkl {
                    http: self.http.clone(),
                    resilience: self.http_resilience.clone(),
                    access_token,
                    client_id,
                    base_url: None,
                }
            }
            ImportListProviderType::AniList => ImportListProviderClient::AniList {
                http: self.http.clone(),
                resilience: self.http_resilience.clone(),
                access_token: clean_secret,
                base_url: None,
            },
            ImportListProviderType::MyAnimeList => {
                let access_token = if allow_oauth_refresh {
                    self.resolve_refreshable_oauth_token(
                        ImportListProviderType::MyAnimeList,
                        override_secret,
                        saved_list_id,
                        grant_id,
                        force_oauth_refresh,
                    )
                    .await?
                } else {
                    clean_secret
                };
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
