//! Trakt OAuth Device Code authorization, token refresh/rotation, and list browsing for Import Lists.
//!
//! Owns `ImportListService` methods for Trakt Device Flow (`start_trakt_oauth`, `poll_trakt_oauth`),
//! server-side `grant_id` resolution (so plaintext OAuth tokens are never returned to browsers),
//! automatic 24-hour token refresh & rotation into `import_lists.secret_enc`, and Trakt list
//! browsing (`browse_trakt_lists`).
//! Does *not* own per-user personal watchlists (`watchlist::trakt_sync`).
//! Invariants: external HTTP runs outside DB write transactions; per-list single-flight mutexes
//! serialize single-use Trakt refresh-token rotation; `grant_id` is actor-bound and consumed on save.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{
    TraktApiError, TraktClient, TraktDevicePollResult, TraktListSummary, TraktOAuthToken,
};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ImportListService;
use super::types::ListOwnerScope;
use super::validation::import_list_secret_aad;
use crate::error::CoreError;

const IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS: i64 = 3_600;

#[derive(Clone)]
pub(super) struct PendingImportListTraktCode {
    pub actor_user_id: UserId,
    pub device_code: SecretString,
    pub expires_at: DateTime<Utc>,
    pub via_relay: bool,
}

#[derive(Clone)]
pub(super) struct AuthorizedImportListTraktGrant {
    pub actor_user_id: UserId,
    pub token: TraktOAuthToken,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListTraktOAuthStart {
    pub poll_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListTraktOAuthPoll {
    /// `"pending"`, `"slow_down"`, `"authorized"`, `"expired"`, or `"denied"`.
    pub status: String,
    pub grant_id: Option<String>,
    pub username: Option<String>,
}

impl ImportListService {
    /// Starts a Trakt Device Code OAuth flow for authorizing a Trakt Import List.
    /// Uses personal Trakt Client ID+Secret when configured, or falls back to the Marquee
    /// Metadata Relay OAuth broker when `use_marquee_relay` is enabled.
    pub async fn start_trakt_oauth(
        &self,
        actor_user_id: UserId,
    ) -> Result<ImportListTraktOAuthStart, CoreError> {
        let (code, via_relay) = if let Ok(client) = self.settings.trakt_client().await
            && client.has_client_secret()
        {
            let c = client
                .start_device_auth()
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
            (c, false)
        } else if let Some(relay) = self.settings.relay_oauth_client().await? {
            let c = relay
                .trakt_start_device()
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
            (c, true)
        } else {
            return Err(CoreError::validation(
                "Trakt Client Secret must be configured in Settings → Metadata (or enable Use Marquee Relay) to authorize Trakt OAuth",
                Some("trakt_client_secret"),
            ));
        };
        let poll_id = Uuid::new_v4().to_string();
        let expires_at = Utc::now() + chrono::Duration::seconds(code.expires_in as i64);
        self.trakt_pending_codes
            .insert(
                poll_id.clone(),
                PendingImportListTraktCode {
                    actor_user_id,
                    device_code: SecretString::from(code.device_code.clone()),
                    expires_at,
                    via_relay,
                },
            )
            .await;
        Ok(ImportListTraktOAuthStart {
            poll_id,
            user_code: code.user_code.clone(),
            verification_url: code.verification_url.clone(),
            expires_in: code.expires_in,
            interval: code.interval,
        })
    }

    /// Polls an in-flight Trakt Device Code flow. On authorization, keeps the OAuth token
    /// server-side under a short-lived `grant_id` (and optionally persists directly to
    /// `saved_list_id.secret_enc`) without ever returning plaintext tokens to the caller.
    pub async fn poll_trakt_oauth(
        &self,
        actor_user_id: UserId,
        poll_id: &str,
        saved_list_id: Option<ImportListId>,
    ) -> Result<ImportListTraktOAuthPoll, CoreError> {
        let clean_id = poll_id.trim();
        if clean_id.is_empty() {
            return Err(CoreError::validation("poll_id is required", Some("poll_id")));
        }
        let Some(pending) = self.trakt_pending_codes.get(clean_id).await else {
            return Ok(ImportListTraktOAuthPoll {
                status: "expired".to_string(),
                grant_id: None,
                username: None,
            });
        };
        if pending.actor_user_id != actor_user_id {
            return Err(CoreError::Forbidden(
                "Trakt activation code belongs to another user".to_string(),
            ));
        }
        if Utc::now() >= pending.expires_at {
            self.trakt_pending_codes.invalidate(clean_id).await;
            return Ok(ImportListTraktOAuthPoll {
                status: "expired".to_string(),
                grant_id: None,
                username: None,
            });
        }
        // Pre-validate `saved_list_id` on ReadDb before polling Trakt so an invalid or
        // non-Trakt ID never consumes the user's single-use Trakt device code.
        if let Some(lid) = saved_list_id {
            let row = import_lists::Entity::find_by_id(lid.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Import list {} not found", lid.as_i64()))
                })?;
            if row.provider != ImportListProviderType::Trakt.as_str() {
                return Err(CoreError::validation(
                    "Import list is not a Trakt provider",
                    Some("saved_list_id"),
                ));
            }
        }

        let poll = if pending.via_relay {
            let relay = self.settings.relay_oauth_client().await?.ok_or_else(|| {
                CoreError::validation(
                    "Marquee Metadata Relay is disabled",
                    Some("use_marquee_relay"),
                )
            })?;
            relay
                .trakt_poll_device(pending.device_code.expose_secret())
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
        } else {
            let client = self.settings.trakt_client().await?;
            client
                .poll_device_token(pending.device_code.expose_secret())
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
        };

        let token = match poll {
            TraktDevicePollResult::Pending => {
                return Ok(ImportListTraktOAuthPoll {
                    status: "pending".to_string(),
                    grant_id: None,
                    username: None,
                });
            }
            TraktDevicePollResult::SlowDown => {
                return Ok(ImportListTraktOAuthPoll {
                    status: "slow_down".to_string(),
                    grant_id: None,
                    username: None,
                });
            }
            TraktDevicePollResult::Expired
            | TraktDevicePollResult::NotFound
            | TraktDevicePollResult::AlreadyUsed => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                return Ok(ImportListTraktOAuthPoll {
                    status: "expired".to_string(),
                    grant_id: None,
                    username: None,
                });
            }
            TraktDevicePollResult::Denied => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                return Ok(ImportListTraktOAuthPoll {
                    status: "denied".to_string(),
                    grant_id: None,
                    username: None,
                });
            }
            TraktDevicePollResult::Authorized(tok) => {
                self.trakt_pending_codes.invalidate(clean_id).await;
                tok
            }
        };

        let username = if pending.via_relay {
            if let Ok(client) = self.settings.trakt_client().await {
                client
                    .get_user_settings(&token.access_token)
                    .await
                    .ok()
                    .map(|p| p.username)
            } else {
                None
            }
        } else {
            let client = self.settings.trakt_client().await?;
            let profile = client
                .get_user_settings(&token.access_token)
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
            Some(profile.username)
        };

        // When re-authorizing an existing saved list, persist directly into `import_lists.secret_enc`
        // and omit `grant_id` so the single-use refresh token is never duplicated onto another list
        // or re-submitted past the short-lived grant TTL.
        if let Some(lid) = saved_list_id {
            self.persist_trakt_token_for_list(lid, &token).await?;
            return Ok(ImportListTraktOAuthPoll {
                status: "authorized".to_string(),
                grant_id: None,
                username,
            });
        }

        let grant_id = Uuid::new_v4().to_string();
        self.trakt_oauth_grants
            .insert(
                grant_id.clone(),
                AuthorizedImportListTraktGrant {
                    actor_user_id,
                    token,
                },
            )
            .await;

        Ok(ImportListTraktOAuthPoll {
            status: "authorized".to_string(),
            grant_id: Some(grant_id),
            username,
        })
    }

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

    pub(super) async fn persist_trakt_token_for_list(
        &self,
        list_id: ImportListId,
        token: &TraktOAuthToken,
    ) -> Result<(), CoreError> {
        let existing_client_id = self
            .resolve_list_secret(None, Some(list_id), Some(ImportListProviderType::Trakt))
            .await
            .ok()
            .flatten()
            .and_then(|raw| extract_trakt_secret_client_id(Some(raw.as_str())));
        let mut val = serde_json::to_value(token).map_err(|e| {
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
        let aad = import_list_secret_aad(list_id.as_i64());
        let enc = self
            .secret_key
            .encrypt_with_aad(&serialized, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt Trakt token failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                let enc = enc.clone();
                Box::pin(async move {
                    let row = import_lists::Entity::find_by_id(list_id.as_i64())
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
                    let mut am: import_lists::ActiveModel = row.into();
                    am.secret_enc = Set(Some(enc));
                    am.updated_at = Set(now);
                    am.update(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Non-destructively resolves a server-side `trakt_oauth_grant_id` (verifying actor ownership)
    /// for read-only pre-save flows (`test`, `browse_trakt_lists`).
    pub(super) async fn resolve_trakt_grant_secret(
        &self,
        grant_id: &str,
        actor_user_id: Option<UserId>,
    ) -> Result<Zeroizing<String>, CoreError> {
        let clean = grant_id.trim();
        let Some(grant) = self.trakt_oauth_grants.get(clean).await else {
            return Err(CoreError::validation(
                "Trakt OAuth authorization expired; please reconnect Trakt and try again",
                Some("trakt_oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            return Err(CoreError::Forbidden(
                "Trakt OAuth grant belongs to another user".to_string(),
            ));
        }
        serde_json::to_string(&grant.token)
            .map(Zeroizing::new)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Serialize Trakt grant failed: {e}")))
    }

    /// Atomically claims (removes) a server-side `trakt_oauth_grant_id`, verifying actor
    /// ownership, and returns the claimed grant alongside its serialized JSON `TraktOAuthToken`
    /// for encrypting into `import_lists.secret_enc`.
    ///
    /// Atomic removal prevents concurrent saves from cloning the same single-use Trakt refresh
    /// token onto multiple lists. Call [`Self::restore_trakt_grant`] if the subsequent DB write fails.
    pub(super) async fn claim_trakt_grant_secret(
        &self,
        grant_id: &str,
        actor_user_id: Option<UserId>,
    ) -> Result<(AuthorizedImportListTraktGrant, Zeroizing<String>), CoreError> {
        let clean = grant_id.trim();
        let Some(grant) = self.trakt_oauth_grants.remove(clean).await else {
            return Err(CoreError::validation(
                "Trakt OAuth authorization expired; please reconnect Trakt and try again",
                Some("trakt_oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            // Put back so another user cannot invalidate the legitimate owner's pending grant.
            self.trakt_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
            return Err(CoreError::Forbidden(
                "Trakt OAuth grant belongs to another user".to_string(),
            ));
        }
        let serialized = serde_json::to_string(&grant.token)
            .map(Zeroizing::new)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Serialize Trakt grant failed: {e}")))?;
        Ok((grant, serialized))
    }

    /// Restores a previously claimed `trakt_oauth_grant_id` when persistence fails before commit.
    pub(super) async fn restore_trakt_grant(
        &self,
        grant_id: &str,
        grant: AuthorizedImportListTraktGrant,
    ) {
        let clean = grant_id.trim();
        if !clean.is_empty() {
            self.trakt_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
        }
    }

    /// Extracts an active Trakt Bearer access token from a stored/override secret, refreshing
    /// and persisting the rotated token pair automatically if it is a JSON `TraktOAuthToken`
    /// nearing its 24-hour expiry (or when `force_refresh == true`).
    ///
    /// Pass `saved_list_id` ONLY when `raw_secret` came from that saved list (never when it came
    /// from an unsaved `grant_id` or manual override), and pass `grant_id` when it came from an
    /// in-memory OAuth grant so refreshed tokens update the grant in-place.
    pub(super) async fn resolve_trakt_access_token(
        &self,
        client: &TraktClient,
        raw_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_refresh: bool,
    ) -> Result<Option<SecretString>, CoreError> {
        let Some(raw) = raw_secret.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if let Ok(token) = serde_json::from_str::<TraktOAuthToken>(raw) {
            if !force_refresh && !token.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS) {
                return Ok(Some(SecretString::from(token.access_token.clone())));
            }

            if let Some(lid) = saved_list_id {
                // Single-flight per-list refresh lock with DB re-read so concurrent sync/test/browse
                // calls never race on Trakt's single-use refresh token.
                let lock = self
                    .trakt_refresh_locks
                    .get_with(lid.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
                    .await;
                let _guard = lock.lock().await;

                let latest = match self
                    .resolve_list_secret(None, Some(lid), Some(ImportListProviderType::Trakt))
                    .await?
                {
                    Some(db_raw) => serde_json::from_str::<TraktOAuthToken>(db_raw.trim()).ok(),
                    None => None,
                };
                let effective = latest.unwrap_or_else(|| token.clone());
                if (effective.refresh_token != token.refresh_token
                    || effective.access_token != token.access_token)
                    && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS)
                {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }
                if !force_refresh && !effective.needs_refresh(IMPORT_LIST_TRAKT_REFRESH_LEEWAY_SECS) {
                    return Ok(Some(SecretString::from(effective.access_token.clone())));
                }

                let refreshed = if client.has_client_secret() {
                    client.refresh_access_token(&effective.refresh_token).await
                } else if let Some(relay) = self.settings.relay_oauth_client().await? {
                    relay.trakt_refresh(&effective.refresh_token).await
                } else {
                    client.refresh_access_token(&effective.refresh_token).await
                }
                .map_err(|e| {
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
                    })?;
                self.persist_trakt_token_for_list(lid, &refreshed).await?;
                return Ok(Some(SecretString::from(refreshed.access_token.clone())));
            }

            let refreshed = if client.has_client_secret() {
                client.refresh_access_token(&token.refresh_token).await
            } else if let Some(relay) = self.settings.relay_oauth_client().await? {
                relay.trakt_refresh(&token.refresh_token).await
            } else {
                client.refresh_access_token(&token.refresh_token).await
            }
            .map_err(|e| {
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
                })?;
            if let Some(gid) = grant_id.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(existing) = self.trakt_oauth_grants.get(gid).await {
                    self.trakt_oauth_grants
                        .insert(
                            gid.to_string(),
                            AuthorizedImportListTraktGrant {
                                actor_user_id: existing.actor_user_id,
                                token: refreshed.clone(),
                            },
                        )
                        .await;
                }
                if let Some(mut existing) = self.provider_oauth_grants.get(gid).await
                    && let Ok(mut val) = serde_json::to_value(&refreshed)
                {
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
            }
            return Ok(Some(SecretString::from(refreshed.access_token.clone())));
        }
        // Fallback: raw access token override (for tests or manual tokens).
        Ok(Some(SecretString::from(raw.to_string())))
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
                    let resolved = if self.provider_oauth_grants.get(gid).await.is_some() {
                        self.resolve_provider_grant_secret(
                            gid,
                            ImportListProviderType::Trakt,
                            Some(actor_user_id),
                        )
                        .await?
                    } else {
                        self.resolve_trakt_grant_secret(gid, Some(actor_user_id))
                            .await?
                    };
                    Some(resolved)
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
                    let resolved = if self.provider_oauth_grants.get(gid).await.is_some() {
                        self.resolve_provider_grant_secret(
                            gid,
                            ImportListProviderType::Trakt,
                            Some(actor_user_id),
                        )
                        .await?
                    } else {
                        self.resolve_trakt_grant_secret(gid, Some(actor_user_id))
                            .await?
                    };
                    (Some(resolved), None)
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
                        // Re-read the latest secret in case the initial call already rotated it.
                        let retry_secret = if let Some(gid) = clean_gid {
                            let resolved = if self.provider_oauth_grants.get(gid).await.is_some() {
                                self.resolve_provider_grant_secret(
                                    gid,
                                    ImportListProviderType::Trakt,
                                    Some(actor_user_id),
                                )
                                .await?
                            } else {
                                self.resolve_trakt_grant_secret(gid, Some(actor_user_id))
                                    .await?
                            };
                            Some(resolved)
                        } else {
                            self.resolve_list_secret(
                                None,
                                persist_list_id,
                                Some(ImportListProviderType::Trakt),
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
