//! Trakt OAuth token refresh/rotation and list browsing for Import Lists.
//!
//! Owns `ImportListService` methods for resolving Trakt clients, single-flight refresh-token
//! rotation into `import_lists.secret_enc`, and Trakt list browsing (`browse_trakt_lists*`).
//! Start/poll authorization lives in `oauth/{start,poll}`.
//! Invariants: external HTTP runs outside write transactions; CAS ciphertext checks +
//! `lock_exclusive_pg` prevent resurrecting cleared tokens or overwriting re-authorized accounts.

use std::sync::Arc;

use chrono::Utc;
use marquee_db::PgLockExt;
use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{TraktApiError, TraktClient, TraktListSummary, TraktOAuthToken};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};

use super::ImportListService;
use super::types::ListOwnerScope;
use super::validation::import_list_secret_aad;
use crate::error::CoreError;

const IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS: i64 = 3_600;

impl ImportListService {
    /// Resolves a [`TraktClient`] from Settings → Metadata, or falls back to the public
    /// `client_id` embedded in a relay-brokered Trakt PKCE OAuth secret JSON when no personal
    /// Trakt Client ID is configured.
    pub(super) async fn resolve_trakt_client(
        &self,
        raw_secret: Option<&str>,
    ) -> Result<TraktClient, CoreError> {
        match self.settings.trakt_client().await {
            Ok(client) => Ok(client),
            Err(err) => {
                if let Some(cid) = extract_trakt_secret_client_id(raw_secret) {
                    return TraktClient::new(
                        self.http.clone(),
                        "",
                        SecretString::from(cid),
                        None,
                    )
                    .map(|c| c.with_resilience(self.http_resilience.clone()))
                    .map_err(|e| CoreError::validation(e.to_string(), Some("trakt_client_id")));
                }
                Err(err)
            }
        }
    }

    pub(super) async fn persist_trakt_token_for_list_if_unchanged(
        &self,
        list_id: ImportListId,
        token: &TraktOAuthToken,
        expected_secret_enc: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();
        let token_owned = token.clone();
        let expected_ct = expected_secret_enc.map(str::to_string);
        self.db
            .write_tx_retry(|tx| {
                let secret_key = secret_key.clone();
                let token_owned = token_owned.clone();
                let expected_ct = expected_ct.clone();
                Box::pin(async move {
                    let row = import_lists::Entity::find_by_id(list_id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                        .ok_or_else(|| {
                            CoreError::NotFound(format!(
                                "Import list {} not found",
                                list_id.as_i64()
                            ))
                        })?;
                    if row.provider != ImportListProviderType::Trakt.as_str() {
                        return Err(CoreError::validation(
                            "Import list is not a Trakt provider",
                            Some("saved_list_id"),
                        ));
                    }
                    if row.secret_enc.as_deref() != expected_ct.as_deref() {
                        return Err(CoreError::Conflict(
                            "Trakt OAuth credentials changed during refresh; retry sync"
                                .to_string(),
                        ));
                    }
                    let aad = import_list_secret_aad(list_id.as_i64());
                    let existing_client_id = row
                        .secret_enc
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .and_then(|ct| secret_key.decrypt_with_aad(ct, aad.as_bytes()).ok())
                        .and_then(|plain| extract_trakt_secret_client_id(Some(plain.expose_secret())));
                    let mut val = serde_json::to_value(&token_owned).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
                    })?;
                    if let Some(cid) = existing_client_id
                        && let Some(obj) = val.as_object_mut()
                    {
                        obj.insert("client_id".to_string(), serde_json::Value::String(cid));
                    }
                    let serialized = Zeroizing::new(serde_json::to_string(&val).map_err(|e| {
                        CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
                    })?);
                    let enc = secret_key
                        .encrypt_with_aad(&serialized, aad.as_bytes())
                        .map_err(|e| {
                            CoreError::Internal(anyhow::anyhow!("Encrypt Trakt token failed: {e}"))
                        })?;
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(enc));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Extracts an active Trakt Bearer access token from a stored/grant/override secret,
    /// refreshing and persisting rotated tokens when `allow_oauth_refresh` is true.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn resolve_trakt_access_token(
        &self,
        client: &TraktClient,
        raw_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_refresh: bool,
        allow_oauth_refresh: bool,
    ) -> Result<Option<SecretString>, CoreError> {
        let Some(raw) = raw_secret.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if allow_oauth_refresh
            && let Ok(token) = serde_json::from_str::<TraktOAuthToken>(raw)
        {
            if !force_refresh && !token.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS) {
                return Ok(Some(SecretString::from(token.access_token.clone())));
            }

            if let Some(lid) = saved_list_id {
                let lock = self
                    .oauth_refresh_locks
                    .get_with(lid.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
                    .await;
                let _guard = lock.lock().await;

                let (expected_ct, latest_plain) = self
                    .read_list_secret_and_ciphertext(lid, ImportListProviderType::Trakt)
                    .await?;
                let Some(db_raw) = latest_plain else {
                    return Err(CoreError::External(
                        "Trakt OAuth credentials were cleared or removed; please reconnect"
                            .to_string(),
                    ));
                };
                let effective =
                    serde_json::from_str::<TraktOAuthToken>(db_raw.trim()).map_err(|_| {
                        CoreError::External(
                            "Stored Trakt OAuth credentials changed format; please reconnect"
                                .to_string(),
                        )
                    })?;
                if (effective.refresh_token != token.refresh_token
                    || effective.access_token != token.access_token)
                    && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS)
                {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }
                if !force_refresh && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS)
                {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }

                let refreshed = self
                    .refresh_trakt_token(client, &effective.refresh_token)
                    .await?;
                self.persist_trakt_token_for_list_if_unchanged(
                    lid,
                    &refreshed,
                    expected_ct.as_deref(),
                )
                .await?;
                return Ok(Some(SecretString::from(refreshed.access_token.clone())));
            }

            if let Some(gid) = grant_id.map(str::trim).filter(|s| !s.is_empty()) {
                let lock = self
                    .grant_refresh_locks
                    .get_with(gid.to_string(), async { Arc::new(tokio::sync::Mutex::new(())) })
                    .await;
                let _guard = lock.lock().await;
                let Some(mut existing) = self.provider_oauth_grants.get(gid).await else {
                    return Err(CoreError::validation(
                        "Trakt OAuth authorization expired; please reconnect and try again",
                        Some("oauth_grant_id"),
                    ));
                };
                let effective = serde_json::from_str::<TraktOAuthToken>(existing.secret_plain.trim())
                    .unwrap_or_else(|_| token.clone());
                if (effective.refresh_token != token.refresh_token
                    || effective.access_token != token.access_token)
                    && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS)
                {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }
                if !force_refresh && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS)
                {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }
                let refreshed = self
                    .refresh_trakt_token(client, &effective.refresh_token)
                    .await?;
                if let Ok(mut val) = serde_json::to_value(&refreshed) {
                    if let Some(cid) =
                        extract_trakt_secret_client_id(Some(existing.secret_plain.as_str()))
                        && let Some(obj) = val.as_object_mut()
                    {
                        obj.insert("client_id".to_string(), serde_json::Value::String(cid));
                    }
                    if let Ok(json) = serde_json::to_string(&val) {
                        existing.secret_plain = Zeroizing::new(json);
                        self.provider_oauth_grants
                            .insert(gid.to_string(), existing)
                            .await;
                    }
                }
                return Ok(Some(SecretString::from(refreshed.access_token.clone())));
            }

            let refreshed = self
                .refresh_trakt_token(client, &token.refresh_token)
                .await?;
            return Ok(Some(SecretString::from(refreshed.access_token.clone())));
        }

        Ok(Some(SecretString::from(raw.to_string())))
    }

    async fn refresh_trakt_token(
        &self,
        client: &TraktClient,
        refresh_token: &str,
    ) -> Result<TraktOAuthToken, CoreError> {
        let res = if client.has_client_secret() {
            client.refresh_access_token(refresh_token).await
        } else if let Some(relay) = self.settings.relay_oauth_client().await? {
            relay.trakt_refresh(refresh_token).await
        } else {
            client.refresh_access_token(refresh_token).await
        };
        res.map_err(|e| {
            if e.downcast_ref::<TraktApiError>()
                .is_some_and(TraktApiError::is_unauthorized)
            {
                CoreError::External(
                    "Trakt OAuth authorization expired or was revoked — reconnect Trakt on this import list"
                        .to_string(),
                )
            } else {
                CoreError::External(redact_secrets_in_text(&e.to_string()))
            }
        })
    }

    /// Browses Trakt lists for global (admin) import lists.
    pub async fn browse_trakt_lists(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
    ) -> Result<Vec<TraktListSummary>, CoreError> {
        self.browse_trakt_lists_scoped(
            scope,
            actor_user_id,
            grant_id,
            saved_list_id,
            ListOwnerScope::GlobalOnly,
        )
        .await
    }

    /// Browses Trakt lists for a personal user import list owned by `actor_user_id`.
    pub async fn browse_personal_trakt_lists(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
    ) -> Result<Vec<TraktListSummary>, CoreError> {
        self.browse_trakt_lists_scoped(
            scope,
            actor_user_id,
            grant_id,
            saved_list_id,
            ListOwnerScope::OwnedBy(actor_user_id),
        )
        .await
    }

    async fn browse_trakt_lists_scoped(
        &self,
        scope: &str,
        actor_user_id: UserId,
        grant_id: Option<&str>,
        saved_list_id: Option<ImportListId>,
        owner_scope: ListOwnerScope,
    ) -> Result<Vec<TraktListSummary>, CoreError> {
        match scope.trim().to_ascii_lowercase().as_str() {
            "trending" | "popular" | "top" => {
                let clean_gid = grant_id.map(str::trim).filter(|s| !s.is_empty());
                let raw_secret = if let Some(gid) = clean_gid {
                    Some(
                        self.resolve_provider_grant_secret(
                            gid,
                            ImportListProviderType::Trakt,
                            Some(actor_user_id),
                        )
                        .await?,
                    )
                } else {
                    self.resolve_list_secret_scoped(
                        None,
                        saved_list_id,
                        Some(ImportListProviderType::Trakt),
                        Some(owner_scope),
                    )
                    .await?
                };
                let client = self
                    .resolve_trakt_client(raw_secret.as_deref().map(String::as_str))
                    .await?;
                client
                    .list_public_lists(scope, 30)
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
            }
            "user" | "mine" => {
                let clean_gid = grant_id.map(str::trim).filter(|s| !s.is_empty());
                let (raw_secret, persist_list_id) = if let Some(gid) = clean_gid {
                    (
                        Some(
                            self.resolve_provider_grant_secret(
                                gid,
                                ImportListProviderType::Trakt,
                                Some(actor_user_id),
                            )
                            .await?,
                        ),
                        None,
                    )
                } else {
                    (
                        self.resolve_list_secret_scoped(
                            None,
                            saved_list_id,
                            Some(ImportListProviderType::Trakt),
                            Some(owner_scope),
                        )
                        .await?,
                        saved_list_id,
                    )
                };
                let client = self
                    .resolve_trakt_client(raw_secret.as_deref().map(String::as_str))
                    .await?;
                let Some(tok) = self
                    .resolve_trakt_access_token(
                        &client,
                        raw_secret.as_deref().map(String::as_str),
                        persist_list_id,
                        clean_gid,
                        false,
                        true,
                    )
                    .await?
                else {
                    return Err(CoreError::validation(
                        "Connect a Trakt account via OAuth first to browse your personal Trakt lists",
                        Some("scope"),
                    ));
                };
                match client.list_user_lists(tok.expose_secret()).await {
                    Ok(lists) => Ok(lists),
                    Err(err)
                        if err
                            .downcast_ref::<TraktApiError>()
                            .is_some_and(TraktApiError::is_unauthorized) =>
                    {
                        let retry_secret = if let Some(gid) = clean_gid {
                            Some(
                                self.resolve_provider_grant_secret(
                                    gid,
                                    ImportListProviderType::Trakt,
                                    Some(actor_user_id),
                                )
                                .await?,
                            )
                        } else {
                            self.resolve_list_secret_scoped(
                                None,
                                persist_list_id,
                                Some(ImportListProviderType::Trakt),
                                Some(owner_scope),
                            )
                            .await?
                        };
                        let Some(refreshed) = self
                            .resolve_trakt_access_token(
                                &client,
                                retry_secret.as_deref().map(String::as_str),
                                persist_list_id,
                                clean_gid,
                                true,
                                true,
                            )
                            .await?
                        else {
                            return Err(CoreError::External(redact_secrets_in_text(
                                &err.to_string(),
                            )));
                        };
                        client
                            .list_user_lists(refreshed.expose_secret())
                            .await
                            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
                    }
                    Err(err) => Err(CoreError::External(redact_secrets_in_text(
                        &err.to_string(),
                    ))),
                }
            }
            other => Err(CoreError::validation(
                format!(
                    "Unsupported Trakt browse scope '{other}' (expected 'user', 'trending', or 'popular')"
                ),
                Some("scope"),
            )),
        }
    }
}

fn extract_trakt_secret_client_id(raw_secret: Option<&str>) -> Option<String> {
    let raw = raw_secret.map(str::trim).filter(|s| s.starts_with('{'))?;
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| {
            v.get("client_id")
                .and_then(|c| c.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}
