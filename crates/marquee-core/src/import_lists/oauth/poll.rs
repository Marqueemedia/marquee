//! Unified OAuth polling and atomic grant minting for Import Lists.
//!
//! Owns `poll_provider_oauth`, `poll_personal_provider_oauth`, and `poll_provider_oauth_scoped`.
//! Does *not* own flow initiation (`oauth::start`) or refresh rotation (`oauth::grants`).
//! Invariants: validates `poll_id` handle, pre-validates `saved_list_id` scope before polling,
//! and atomically consumes pending sessions via `.remove()` on every `Authorized` branch.

use chrono::Utc;
use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::{
    RelayOAuthPollResult, RelaySimklPollResult, RelayTmdbPollResult, RelayTraktPkcePollResult,
};
use marquee_integrations::media_servers::PlexTvClient;
use marquee_integrations::{TraktClient, TraktDevicePollResult, TraktOAuthToken};
use sea_orm::EntityTrait;
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use super::{
    AuthorizedProviderOAuthGrant, ImportListOAuthPoll, PendingProviderOAuthState,
    SimklStoredSecret, StoredOAuthTokenBundle, TmdbV4StoredSecret,
};
use crate::error::CoreError;
use crate::import_lists::ImportListService;
use crate::import_lists::types::ListOwnerScope;
use crate::import_lists::validation::validate_oauth_handle;

impl ImportListService {
    /// Polls an in-flight unified OAuth flow for global (admin) import lists.
    pub async fn poll_provider_oauth(
        &self,
        actor_user_id: UserId,
        provider: ImportListProviderType,
        poll_id: &str,
        saved_list_id: Option<ImportListId>,
    ) -> Result<ImportListOAuthPoll, CoreError> {
        self.poll_provider_oauth_scoped(
            actor_user_id,
            provider,
            poll_id,
            saved_list_id,
            ListOwnerScope::GlobalOnly,
        )
        .await
    }

    /// Polls an in-flight unified OAuth flow for a personal user import list owned by `actor_user_id`.
    pub async fn poll_personal_provider_oauth(
        &self,
        actor_user_id: UserId,
        provider: ImportListProviderType,
        poll_id: &str,
        saved_list_id: Option<ImportListId>,
    ) -> Result<ImportListOAuthPoll, CoreError> {
        self.poll_provider_oauth_scoped(
            actor_user_id,
            provider,
            poll_id,
            saved_list_id,
            ListOwnerScope::OwnedBy(actor_user_id),
        )
        .await
    }

    pub(super) async fn poll_provider_oauth_scoped(
        &self,
        actor_user_id: UserId,
        provider: ImportListProviderType,
        poll_id: &str,
        saved_list_id: Option<ImportListId>,
        scope: ListOwnerScope,
    ) -> Result<ImportListOAuthPoll, CoreError> {
        let clean_id = validate_oauth_handle(poll_id, "poll_id")?;
        let Some(pending) = self.provider_oauth_pending.get(&clean_id).await else {
            return Ok(poll_status("expired"));
        };
        if pending.actor_user_id != actor_user_id {
            return Err(CoreError::Forbidden(
                "OAuth session belongs to another user".to_string(),
            ));
        }
        if pending.provider != provider {
            return Err(CoreError::validation(
                "OAuth poll_id belongs to a different provider",
                Some("poll_id"),
            ));
        }
        if Utc::now() >= pending.expires_at {
            self.provider_oauth_pending.invalidate(&clean_id).await;
            return Ok(poll_status("expired"));
        }
        // Pre-validate `saved_list_id` on ReadDb before polling upstream so an invalid list ID
        // never consumes a one-time OAuth code/session.
        if let Some(lid) = saved_list_id {
            let row = import_lists::Entity::find_by_id(lid.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Import list {} not found", lid.as_i64()))
                })?;
            if !scope.matches(row.owner_user_id.as_deref()) {
                return Err(CoreError::NotFound(format!(
                    "Import list {} not found",
                    lid.as_i64()
                )));
            }
            if row.provider != provider.as_str() {
                return Err(CoreError::validation(
                    format!("Import list is not a {} provider", provider.as_str()),
                    Some("saved_list_id"),
                ));
            }
        }

        let (secret_plain, account_id, username): (
            Zeroizing<String>,
            Option<String>,
            Option<String>,
        ) = match pending.state {
            PendingProviderOAuthState::Plex {
                pin_id,
                ref code,
                ref client_identifier,
            } => {
                let plex_tv = PlexTvClient::new(
                    self.http.clone(),
                    marquee_integrations::media_servers::DEFAULT_PLEX_TV_BASE_URL,
                    client_identifier,
                );
                let Some(auth_token) = plex_tv
                    .poll_pin(pin_id, code)
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
                else {
                    return Ok(poll_status("pending"));
                };
                if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                    return Ok(poll_status("expired"));
                }
                let token_str = auth_token.expose_secret().to_string();
                let username = plex_tv
                    .fetch_user(&token_str)
                    .await
                    .ok()
                    .and_then(|u| u.username);
                (Zeroizing::new(token_str), None, username)
            }
            PendingProviderOAuthState::TraktDirect { ref device_code } => {
                let client = self.settings.trakt_client().await?;
                let poll = client
                    .poll_device_token(device_code.expose_secret())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let tok = match map_trakt_poll(poll) {
                    PollOutcome::Terminal(res) => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(res);
                    }
                    PollOutcome::Wait(res) => return Ok(res),
                    PollOutcome::Authorized(tok) => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        tok
                    }
                };
                let username = client
                    .get_user_settings(&tok.access_token)
                    .await
                    .ok()
                    .map(|p| p.username);
                let json = serde_json::to_string(&tok).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
                })?;
                (Zeroizing::new(json), None, username)
            }
            PendingProviderOAuthState::TraktRelayPkce {
                ref state,
                ref poll_secret,
            } => {
                let relay = self.require_relay_oauth_client().await?;
                let poll = relay
                    .trakt_poll_pkce(state, poll_secret.expose_secret())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let (tok, relay_client_id) = match poll {
                    RelayTraktPkcePollResult::Pending => return Ok(poll_status("pending")),
                    RelayTraktPkcePollResult::Denied => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("denied"));
                    }
                    RelayTraktPkcePollResult::Expired => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("expired"));
                    }
                    RelayTraktPkcePollResult::Authorized { token, client_id } => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        (token, client_id)
                    }
                };
                let username = if let Ok(client) = self.settings.trakt_client().await {
                    client
                        .get_user_settings(&tok.access_token)
                        .await
                        .ok()
                        .map(|p| p.username)
                } else if let Some(ref cid) = relay_client_id
                    && let Ok(client) = TraktClient::new(
                        self.http.clone(),
                        "",
                        SecretString::from(cid.clone()),
                        None,
                    )
                {
                    client
                        .with_resilience(self.http_resilience.clone())
                        .get_user_settings(&tok.access_token)
                        .await
                        .ok()
                        .map(|p| p.username)
                } else {
                    None
                };
                let mut val = serde_json::to_value(&tok).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
                })?;
                if let Some(cid) = relay_client_id
                    && let Some(obj) = val.as_object_mut()
                {
                    obj.insert("client_id".to_string(), serde_json::Value::String(cid));
                }
                let json = serde_json::to_string(&val).map_err(|e| {
                    CoreError::Internal(anyhow::anyhow!("Serialize Trakt token failed: {e}"))
                })?;
                (Zeroizing::new(json), None, username)
            }
            PendingProviderOAuthState::Tmdb { ref request_token } => {
                let relay = self.require_relay_oauth_client().await?;
                let poll = relay
                    .tmdb_poll(request_token.expose_secret())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                match poll {
                    RelayTmdbPollResult::Pending => return Ok(poll_status("pending")),
                    RelayTmdbPollResult::Expired => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("expired"));
                    }
                    RelayTmdbPollResult::Authorized {
                        access_token,
                        account_id,
                    } => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        let stored = TmdbV4StoredSecret {
                            access_token: access_token.expose_secret().to_string(),
                            account_id: account_id.clone(),
                        };
                        let json = serde_json::to_string(&stored).map_err(|e| {
                            CoreError::Internal(anyhow::anyhow!(
                                "Serialize TMDB v4 secret failed: {e}"
                            ))
                        })?;
                        (Zeroizing::new(json), Some(account_id), None)
                    }
                }
            }
            PendingProviderOAuthState::Simkl { ref user_code } => {
                let relay = self.require_relay_oauth_client().await?;
                let poll = relay
                    .simkl_poll_pin(user_code)
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                match poll {
                    RelaySimklPollResult::Pending => return Ok(poll_status("pending")),
                    RelaySimklPollResult::Expired => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("expired"));
                    }
                    RelaySimklPollResult::Authorized {
                        access_token,
                        client_id,
                    } => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        let raw_plain = if client_id.is_some() {
                            let stored = SimklStoredSecret {
                                access_token: access_token.expose_secret().to_string(),
                                client_id,
                            };
                            serde_json::to_string(&stored).map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!(
                                    "Serialize Simkl secret failed: {e}"
                                ))
                            })?
                        } else {
                            access_token.expose_secret().to_string()
                        };
                        (Zeroizing::new(raw_plain), None, None)
                    }
                }
            }
            PendingProviderOAuthState::MdbList { ref device_code } => {
                let relay = self.require_relay_oauth_client().await?;
                let poll = relay
                    .mdblist_poll_device(device_code.expose_secret())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                match poll {
                    RelayOAuthPollResult::Pending => return Ok(poll_status("pending")),
                    RelayOAuthPollResult::SlowDown => return Ok(poll_status("slow_down")),
                    RelayOAuthPollResult::Denied => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("denied"));
                    }
                    RelayOAuthPollResult::Expired => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("expired"));
                    }
                    RelayOAuthPollResult::Authorized(tok) => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        let bundle = StoredOAuthTokenBundle {
                            access_token: tok.access_token.expose_secret().to_string(),
                            refresh_token: tok
                                .refresh_token
                                .map(|r| r.expose_secret().to_string()),
                            expires_at: tok.expires_in.map(|e| Utc::now().timestamp() + e),
                        };
                        let json = serde_json::to_string(&bundle).map_err(|e| {
                            CoreError::Internal(anyhow::anyhow!(
                                "Serialize MDBList OAuth token failed: {e}"
                            ))
                        })?;
                        (Zeroizing::new(json), None, None)
                    }
                }
            }
            PendingProviderOAuthState::Callback {
                relay_provider,
                ref state,
                ref poll_secret,
            } => {
                let relay = self.require_relay_oauth_client().await?;
                let poll = relay
                    .callback_poll(relay_provider, state, poll_secret.expose_secret())
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                match poll {
                    RelayOAuthPollResult::Pending => return Ok(poll_status("pending")),
                    RelayOAuthPollResult::SlowDown => return Ok(poll_status("slow_down")),
                    RelayOAuthPollResult::Denied => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("denied"));
                    }
                    RelayOAuthPollResult::Expired => {
                        self.provider_oauth_pending.invalidate(&clean_id).await;
                        return Ok(poll_status("expired"));
                    }
                    RelayOAuthPollResult::Authorized(tok) => {
                        if self.provider_oauth_pending.remove(&clean_id).await.is_none() {
                            return Ok(poll_status("expired"));
                        }
                        let plain = if provider == ImportListProviderType::MyAnimeList {
                            let bundle = StoredOAuthTokenBundle {
                                access_token: tok.access_token.expose_secret().to_string(),
                                refresh_token: tok
                                    .refresh_token
                                    .map(|r| r.expose_secret().to_string()),
                                expires_at: tok.expires_in.map(|e| Utc::now().timestamp() + e),
                            };
                            serde_json::to_string(&bundle).map_err(|e| {
                                CoreError::Internal(anyhow::anyhow!(
                                    "Serialize MyAnimeList OAuth token failed: {e}"
                                ))
                            })?
                        } else {
                            tok.access_token.expose_secret().to_string()
                        };
                        (Zeroizing::new(plain), None, None)
                    }
                }
            }
        };

        if let Some(lid) = saved_list_id {
            self.persist_provider_secret_for_list_scoped(lid, provider, &secret_plain, scope)
                .await?;
            return Ok(ImportListOAuthPoll {
                status: "authorized".to_string(),
                grant_id: None,
                account_id,
                username,
            });
        }

        let grant_id = Uuid::new_v4().to_string();
        self.provider_oauth_grants
            .insert(
                grant_id.clone(),
                AuthorizedProviderOAuthGrant {
                    actor_user_id,
                    provider,
                    secret_plain,
                },
            )
            .await;

        Ok(ImportListOAuthPoll {
            status: "authorized".to_string(),
            grant_id: Some(grant_id),
            account_id,
            username,
        })
    }
}

fn poll_status(status: &str) -> ImportListOAuthPoll {
    ImportListOAuthPoll {
        status: status.to_string(),
        grant_id: None,
        account_id: None,
        username: None,
    }
}

enum PollOutcome {
    Wait(ImportListOAuthPoll),
    Terminal(ImportListOAuthPoll),
    Authorized(TraktOAuthToken),
}

fn map_trakt_poll(poll: TraktDevicePollResult) -> PollOutcome {
    match poll {
        TraktDevicePollResult::Pending => PollOutcome::Wait(poll_status("pending")),
        TraktDevicePollResult::SlowDown => PollOutcome::Wait(poll_status("slow_down")),
        TraktDevicePollResult::Expired
        | TraktDevicePollResult::NotFound
        | TraktDevicePollResult::AlreadyUsed => PollOutcome::Terminal(poll_status("expired")),
        TraktDevicePollResult::Denied => PollOutcome::Terminal(poll_status("denied")),
        TraktDevicePollResult::Authorized(tok) => PollOutcome::Authorized(tok),
    }
}
