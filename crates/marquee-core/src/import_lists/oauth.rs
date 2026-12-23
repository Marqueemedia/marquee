//! Unified OAuth authorization, server-side grant management, and token refresh for Import Lists.
//!
//! Owns `ImportListService` methods for live OAuth provider capability discovery
//! (`get_oauth_providers`), unified start/poll (`start_provider_oauth`, `poll_provider_oauth`)
//! across Plex (direct PIN), Trakt (BYO or relay), TMDB v4, Simkl, MDBList, AniList, and
//! MyAnimeList, actor-bound `oauth_grant_id` lifecycle, and automatic token refresh for
//! MyAnimeList and MDBList via `RelayOAuthClient`.
//! Does *not* own Trakt-specific legacy endpoints/browsing (`import_lists::trakt_oauth`) or
//! DB list CRUD (`import_lists::service`).
//! Invariants: plaintext OAuth tokens are never returned to browsers; `grant_id` is actor-bound,
//! provider-bound, and atomically claimed on save; single-flight per-list mutexes serialize
//! rotating refresh tokens (`mal_refresh`, `mdblist_refresh`).

use std::sync::Arc;

use chrono::{DateTime, Utc};
use marquee_db::entities::import_lists;
use marquee_domain::{ImportListId, ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::{
    RelayOAuthPollResult, RelaySimklPollResult, RelayTmdbPollResult, RelayTraktPkcePollResult,
};
use marquee_integrations::media_servers::PlexTvClient;
use marquee_integrations::{TraktClient, TraktDevicePollResult, TraktOAuthToken};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::zeroize::Zeroizing;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::ImportListService;
use super::service::import_list_secret_aad;
use crate::error::CoreError;

const OAUTH_REFRESH_LEEWAY_SECS: i64 = 3_600;
const PLEX_PIN_EXPIRES_SECS: u64 = 900;
const PLEX_PIN_POLL_INTERVAL_SECS: u64 = 2;

/// Live OAuth capability flags for Import List providers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportListOAuthProviders {
    /// Always `true` (direct `plex.tv` PIN OAuth requires no relay credentials).
    pub plex: bool,
    /// `true` when personal Trakt Client ID+Secret OR relay Trakt OAuth is enabled.
    pub trakt: bool,
    /// `true` when the metadata relay advertises TMDB v4 OAuth.
    pub tmdb: bool,
    /// `true` when the metadata relay advertises Simkl PIN OAuth.
    pub simkl: bool,
    /// `true` when the metadata relay advertises AniList OAuth.
    pub anilist: bool,
    /// `true` when the metadata relay advertises MyAnimeList OAuth.
    pub myanimelist: bool,
    /// `true` when the metadata relay advertises MDBList Device OAuth.
    pub mdblist: bool,
}

/// Unified OAuth start response for `POST /api/v1/import-lists/providers/{provider}/oauth/start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListOAuthStart {
    pub poll_id: String,
    /// `"device_code"` (Trakt, MDBList, Simkl) or `"browser_redirect"` (Plex, TMDB, AniList, MyAnimeList).
    pub flow_type: String,
    pub authorize_url: Option<String>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

/// Unified OAuth poll response for `POST /api/v1/import-lists/providers/{provider}/oauth/poll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListOAuthPoll {
    /// `"pending"`, `"slow_down"`, `"authorized"`, `"expired"`, or `"denied"`.
    pub status: String,
    pub grant_id: Option<String>,
    pub account_id: Option<String>,
    pub username: Option<String>,
}

/// Encrypted JSON structure stored in `import_lists.secret_enc` for TMDB v4 user OAuth lists.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct TmdbV4StoredSecret {
    pub access_token: String,
    pub account_id: String,
}

/// Encrypted JSON structure stored in `import_lists.secret_enc` for refreshable OAuth providers
/// (MyAnimeList, MDBList OAuth).
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct StoredOAuthTokenBundle {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

impl StoredOAuthTokenBundle {
    pub(super) fn needs_refresh(&self, leeway_secs: i64) -> bool {
        let Some(exp) = self.expires_at else {
            return false;
        };
        Utc::now().timestamp() + leeway_secs >= exp
    }
}

#[derive(Clone)]
pub(super) enum PendingProviderOAuthState {
    Plex {
        pin_id: i64,
        code: String,
        client_identifier: String,
    },
    TraktDirect {
        device_code: SecretString,
    },
    TraktRelayPkce {
        state: String,
        poll_secret: SecretString,
    },
    Tmdb {
        request_token: SecretString,
    },
    Simkl {
        user_code: String,
    },
    MdbList {
        device_code: SecretString,
    },
    Callback {
        relay_provider: &'static str,
        state: String,
        poll_secret: SecretString,
    },
}

#[derive(Clone)]
pub(super) struct PendingProviderOAuth {
    pub actor_user_id: UserId,
    pub provider: ImportListProviderType,
    pub state: PendingProviderOAuthState,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone)]
pub(super) struct AuthorizedProviderOAuthGrant {
    pub actor_user_id: UserId,
    pub provider: ImportListProviderType,
    pub secret_plain: Zeroizing<String>,
}

impl ImportListService {
    /// Returns which Import List providers currently support 1-click OAuth (direct Plex PIN,
    /// personal Trakt credentials, and live relay `/oauth/providers` capability flags).
    /// Fails open to `false` for relay providers if the relay is disabled, unreachable, or older.
    pub async fn get_oauth_providers(&self) -> ImportListOAuthProviders {
        let mut out = ImportListOAuthProviders {
            plex: true,
            ..Default::default()
        };
        if let Ok(client) = self.settings.trakt_client().await
            && client.has_client_secret()
        {
            out.trakt = true;
        }
        if let Ok(Some(relay)) = self.settings.relay_oauth_client().await
            && let Ok(caps) = relay.fetch_providers().await
        {
            out.trakt = out.trakt || caps.trakt;
            out.tmdb = caps.tmdb;
            out.simkl = caps.simkl;
            out.anilist = caps.anilist;
            out.myanimelist = caps.mal;
            out.mdblist = caps.mdblist;
        }
        out
    }

    /// Starts a unified OAuth flow for the specified Import List provider.
    pub async fn start_provider_oauth(
        &self,
        actor_user_id: UserId,
        provider: ImportListProviderType,
    ) -> Result<ImportListOAuthStart, CoreError> {
        let poll_id = Uuid::new_v4().to_string();
        match provider {
            ImportListProviderType::Plex => {
                let client_identifier = self.settings.instance_client_id().await?;
                let pin = PlexTvClient::new(self.http.clone(), "", &client_identifier)
                    .create_pin()
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(PLEX_PIN_EXPIRES_SECS as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::Plex {
                                pin_id: pin.id,
                                code: pin.code.clone(),
                                client_identifier,
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "browser_redirect".to_string(),
                    authorize_url: Some(pin.auth_url),
                    verification_url: None,
                    user_code: Some(pin.code),
                    expires_in: PLEX_PIN_EXPIRES_SECS,
                    interval: PLEX_PIN_POLL_INTERVAL_SECS,
                })
            }
            ImportListProviderType::Trakt => {
                // Prefer personal Trakt Client ID+Secret when configured; fall back to relay broker.
                if let Ok(client) = self.settings.trakt_client().await
                    && client.has_client_secret()
                {
                    let code = client
                        .start_device_auth()
                        .await
                        .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                    let expires_at = Utc::now() + chrono::Duration::seconds(code.expires_in as i64);
                    self.provider_oauth_pending
                        .insert(
                            poll_id.clone(),
                            PendingProviderOAuth {
                                actor_user_id,
                                provider,
                                state: PendingProviderOAuthState::TraktDirect {
                                    device_code: SecretString::from(code.device_code.clone()),
                                },
                                expires_at,
                            },
                        )
                        .await;
                    return Ok(ImportListOAuthStart {
                        poll_id,
                        flow_type: "device_code".to_string(),
                        authorize_url: None,
                        verification_url: Some(code.verification_url.clone()),
                        user_code: Some(code.user_code.clone()),
                        expires_in: code.expires_in,
                        interval: code.interval,
                    });
                }
                let relay = self.require_relay_oauth_client().await?;
                let start = relay
                    .trakt_start_pkce()
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::TraktRelayPkce {
                                state: start.state,
                                poll_secret: start.poll_secret,
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "browser_redirect".to_string(),
                    authorize_url: Some(start.authorize_url),
                    verification_url: None,
                    user_code: None,
                    expires_in: start.expires_in,
                    interval: start.interval,
                })
            }
            ImportListProviderType::Tmdb => {
                let relay = self.require_relay_oauth_client().await?;
                let start = relay
                    .tmdb_start()
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::Tmdb {
                                request_token: start.request_token,
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "browser_redirect".to_string(),
                    authorize_url: Some(start.authorize_url),
                    verification_url: None,
                    user_code: None,
                    expires_in: start.expires_in,
                    interval: start.interval,
                })
            }
            ImportListProviderType::Simkl => {
                let relay = self.require_relay_oauth_client().await?;
                let start = relay
                    .simkl_start_pin()
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::Simkl {
                                user_code: start.user_code.clone(),
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "device_code".to_string(),
                    authorize_url: None,
                    verification_url: Some(start.verification_url),
                    user_code: Some(start.user_code),
                    expires_in: start.expires_in,
                    interval: start.interval,
                })
            }
            ImportListProviderType::MdbList => {
                let relay = self.require_relay_oauth_client().await?;
                let start = relay
                    .mdblist_start_device()
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::MdbList {
                                device_code: start.device_code,
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "device_code".to_string(),
                    authorize_url: start.verification_uri_complete,
                    verification_url: Some(start.verification_uri),
                    user_code: Some(start.user_code),
                    expires_in: start.expires_in,
                    interval: start.interval,
                })
            }
            ImportListProviderType::AniList | ImportListProviderType::MyAnimeList => {
                let relay_provider = if provider == ImportListProviderType::AniList {
                    "anilist"
                } else {
                    "mal"
                };
                let relay = self.require_relay_oauth_client().await?;
                let start = relay
                    .callback_start(relay_provider)
                    .await
                    .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at = Utc::now() + chrono::Duration::seconds(start.expires_in as i64);
                self.provider_oauth_pending
                    .insert(
                        poll_id.clone(),
                        PendingProviderOAuth {
                            actor_user_id,
                            provider,
                            state: PendingProviderOAuthState::Callback {
                                relay_provider,
                                state: start.state,
                                poll_secret: start.poll_secret,
                            },
                            expires_at,
                        },
                    )
                    .await;
                Ok(ImportListOAuthStart {
                    poll_id,
                    flow_type: "browser_redirect".to_string(),
                    authorize_url: Some(start.authorize_url),
                    verification_url: None,
                    user_code: None,
                    expires_in: start.expires_in,
                    interval: start.interval,
                })
            }
            ImportListProviderType::Letterboxd
            | ImportListProviderType::CustomJson
            | ImportListProviderType::CustomRss => Err(CoreError::validation(
                format!("Provider '{}' does not support OAuth sign-in", provider.as_str()),
                Some("provider"),
            )),
        }
    }

    /// Polls an in-flight unified OAuth flow. On authorization, keeps tokens server-side under a
    /// short-lived actor-bound `grant_id` (or persists directly to `saved_list_id.secret_enc`).
    pub async fn poll_provider_oauth(
        &self,
        actor_user_id: UserId,
        provider: ImportListProviderType,
        poll_id: &str,
        saved_list_id: Option<ImportListId>,
    ) -> Result<ImportListOAuthPoll, CoreError> {
        let clean_id = poll_id.trim();
        if clean_id.is_empty() {
            return Err(CoreError::validation("poll_id is required", Some("poll_id")));
        }
        let Some(pending) = self.provider_oauth_pending.get(clean_id).await else {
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
            self.provider_oauth_pending.invalidate(clean_id).await;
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
            if row.provider != provider.as_str() {
                return Err(CoreError::validation(
                    format!("Import list is not a {} provider", provider.as_str()),
                    Some("saved_list_id"),
                ));
            }
        }

        let (secret_plain, account_id, username): (Zeroizing<String>, Option<String>, Option<String>) =
            match pending.state {
                PendingProviderOAuthState::Plex {
                    pin_id,
                    ref code,
                    ref client_identifier,
                } => {
                    let plex_tv = PlexTvClient::new(self.http.clone(), "", client_identifier);
                    let Some(auth_token) = plex_tv
                        .poll_pin(pin_id, code)
                        .await
                        .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?
                    else {
                        return Ok(poll_status("pending"));
                    };
                    self.provider_oauth_pending.invalidate(clean_id).await;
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(res);
                        }
                        PollOutcome::Wait(res) => return Ok(res),
                        PollOutcome::Authorized(tok) => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("denied"));
                        }
                        RelayTraktPkcePollResult::Expired => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("expired"));
                        }
                        RelayTraktPkcePollResult::Authorized { token, client_id } => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("expired"));
                        }
                        RelayTmdbPollResult::Authorized {
                            access_token,
                            account_id,
                        } => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("expired"));
                        }
                        RelaySimklPollResult::Authorized { access_token } => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            (
                                Zeroizing::new(access_token.expose_secret().to_string()),
                                None,
                                None,
                            )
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("denied"));
                        }
                        RelayOAuthPollResult::Expired => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("expired"));
                        }
                        RelayOAuthPollResult::Authorized(tok) => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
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
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("denied"));
                        }
                        RelayOAuthPollResult::Expired => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
                            return Ok(poll_status("expired"));
                        }
                        RelayOAuthPollResult::Authorized(tok) => {
                            self.provider_oauth_pending.invalidate(clean_id).await;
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
                                // AniList access tokens are long-lived (1 year) without refresh tokens.
                                tok.access_token.expose_secret().to_string()
                            };
                            (Zeroizing::new(plain), None, None)
                        }
                    }
                }
            };

        if let Some(lid) = saved_list_id {
            self.persist_provider_secret_for_list(lid, provider, &secret_plain)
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

    async fn require_relay_oauth_client(
        &self,
    ) -> Result<marquee_integrations::lists::RelayOAuthClient, CoreError> {
        self.settings.relay_oauth_client().await?.ok_or_else(|| {
            CoreError::validation(
                "Marquee Metadata Relay is disabled; enable Use Marquee Relay in Settings → Metadata to use 1-click OAuth",
                Some("use_marquee_relay"),
            )
        })
    }

    pub(super) async fn persist_provider_secret_for_list(
        &self,
        list_id: ImportListId,
        expected_provider: ImportListProviderType,
        secret_plain: &str,
    ) -> Result<(), CoreError> {
        let aad = import_list_secret_aad(list_id.as_i64());
        let enc = self
            .secret_key
            .encrypt_with_aad(secret_plain, aad.as_bytes())
            .map_err(|e| CoreError::Internal(anyhow::anyhow!("Encrypt OAuth secret failed: {e}")))?;
        let now = Utc::now().fixed_offset();
        let expected = expected_provider.as_str().to_string();
        self.db
            .write_tx_retry(|tx| {
                let enc = enc.clone();
                let expected = expected.clone();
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
                    if row.provider != expected {
                        return Err(CoreError::validation(
                            format!("Import list is not a {expected} provider"),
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

    /// Non-destructively resolves a server-side `oauth_grant_id` for read-only pre-save tests.
    pub(super) async fn resolve_provider_grant_secret(
        &self,
        grant_id: &str,
        expected_provider: ImportListProviderType,
        actor_user_id: Option<UserId>,
    ) -> Result<Zeroizing<String>, CoreError> {
        let clean = grant_id.trim();
        let Some(grant) = self.provider_oauth_grants.get(clean).await else {
            return Err(CoreError::validation(
                "OAuth authorization expired; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            return Err(CoreError::Forbidden(
                "OAuth grant belongs to another user".to_string(),
            ));
        }
        if grant.provider != expected_provider {
            return Err(CoreError::validation(
                format!(
                    "OAuth grant belongs to provider '{}', not '{}'",
                    grant.provider.as_str(),
                    expected_provider.as_str()
                ),
                Some("oauth_grant_id"),
            ));
        }
        Ok(grant.secret_plain)
    }

    /// Atomically claims (removes) a server-side `oauth_grant_id` for save persistence.
    pub(super) async fn claim_provider_grant_secret(
        &self,
        grant_id: &str,
        expected_provider: ImportListProviderType,
        actor_user_id: Option<UserId>,
    ) -> Result<(AuthorizedProviderOAuthGrant, Zeroizing<String>), CoreError> {
        let clean = grant_id.trim();
        let Some(grant) = self.provider_oauth_grants.remove(clean).await else {
            return Err(CoreError::validation(
                "OAuth authorization expired; please reconnect and try again",
                Some("oauth_grant_id"),
            ));
        };
        if let Some(uid) = actor_user_id
            && grant.actor_user_id != uid
        {
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
            return Err(CoreError::Forbidden(
                "OAuth grant belongs to another user".to_string(),
            ));
        }
        if grant.provider != expected_provider {
            let actual = grant.provider.as_str();
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
            return Err(CoreError::validation(
                format!(
                    "OAuth grant belongs to provider '{actual}', not '{}'",
                    expected_provider.as_str()
                ),
                Some("oauth_grant_id"),
            ));
        }
        let secret = grant.secret_plain.clone();
        Ok((grant, secret))
    }

    pub(super) async fn restore_provider_grant(
        &self,
        grant_id: &str,
        grant: AuthorizedProviderOAuthGrant,
    ) {
        let clean = grant_id.trim();
        if !clean.is_empty() {
            self.provider_oauth_grants
                .insert(clean.to_string(), grant)
                .await;
        }
    }

    /// Resolves a Bearer access token for a refreshable relay-brokered OAuth provider
    /// (`MyAnimeList` or OAuth-connected `MdbList`), automatically refreshing and persisting
    /// rotated tokens when nearing expiry (or when `force_refresh == true`).
    pub(super) async fn resolve_refreshable_oauth_token(
        &self,
        provider: ImportListProviderType,
        raw_secret: Option<&str>,
        saved_list_id: Option<ImportListId>,
        grant_id: Option<&str>,
        force_refresh: bool,
    ) -> Result<Option<SecretString>, CoreError> {
        let Some(raw) = raw_secret.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Ok(bundle) = serde_json::from_str::<StoredOAuthTokenBundle>(raw) else {
            // Raw token or API key string (e.g. manual MDBList API key or static token).
            return Ok(Some(SecretString::from(raw.to_string())));
        };
        if !force_refresh && !bundle.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS) {
            return Ok(Some(SecretString::from(bundle.access_token)));
        }
        let Some(refresh_tok) = bundle
            .refresh_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(Some(SecretString::from(bundle.access_token)));
        };

        let relay = self.require_relay_oauth_client().await?;
        if let Some(lid) = saved_list_id {
            let lock = self
                .trakt_refresh_locks
                .get_with(lid.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
                .await;
            let _guard = lock.lock().await;

            let latest = match self
                .resolve_list_secret(None, Some(lid), Some(provider))
                .await?
            {
                Some(db_raw) => serde_json::from_str::<StoredOAuthTokenBundle>(db_raw.trim()).ok(),
                None => None,
            };
            let effective = latest.unwrap_or_else(|| bundle.clone());
            if !force_refresh && !effective.needs_refresh(OAUTH_REFRESH_LEEWAY_SECS) {
                return Ok(Some(SecretString::from(effective.access_token)));
            }
            let rt = effective
                .refresh_token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(refresh_tok);
            let refreshed = refresh_via_relay(&relay, provider, rt).await?;
            let next_bundle = StoredOAuthTokenBundle {
                access_token: refreshed.access_token.expose_secret().to_string(),
                refresh_token: refreshed
                    .refresh_token
                    .map(|r| r.expose_secret().to_string())
                    .or_else(|| effective.refresh_token.clone()),
                expires_at: refreshed.expires_in.map(|e| Utc::now().timestamp() + e),
            };
            let json = serde_json::to_string(&next_bundle).map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("Serialize refreshed OAuth token failed: {e}"))
            })?;
            self.persist_provider_secret_for_list(lid, provider, &json)
                .await?;
            return Ok(Some(SecretString::from(next_bundle.access_token)));
        }

        let refreshed = refresh_via_relay(&relay, provider, refresh_tok).await?;
        let next_bundle = StoredOAuthTokenBundle {
            access_token: refreshed.access_token.expose_secret().to_string(),
            refresh_token: refreshed
                .refresh_token
                .map(|r| r.expose_secret().to_string())
                .or_else(|| bundle.refresh_token.clone()),
            expires_at: refreshed.expires_in.map(|e| Utc::now().timestamp() + e),
        };
        if let Some(gid) = grant_id.map(str::trim).filter(|s| !s.is_empty())
            && let Some(mut grant) = self.provider_oauth_grants.get(gid).await
            && let Ok(json) = serde_json::to_string(&next_bundle)
        {
            grant.secret_plain = Zeroizing::new(json);
            self.provider_oauth_grants
                .insert(gid.to_string(), grant)
                .await;
        }
        Ok(Some(SecretString::from(next_bundle.access_token)))
    }
}

async fn refresh_via_relay(
    relay: &marquee_integrations::lists::RelayOAuthClient,
    provider: ImportListProviderType,
    refresh_token: &str,
) -> Result<marquee_integrations::lists::RelayOAuthToken, CoreError> {
    let res = match provider {
        ImportListProviderType::MyAnimeList => relay.mal_refresh(refresh_token).await,
        ImportListProviderType::MdbList => relay.mdblist_refresh(refresh_token).await,
        other => {
            return Err(CoreError::validation(
                format!("Provider '{}' does not support relay token refresh", other.as_str()),
                Some("provider"),
            ));
        }
    };
    res.map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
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
