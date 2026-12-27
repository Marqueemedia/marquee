//! Unified OAuth flow initiation across Plex, Trakt, TMDB v4, Simkl, MDBList, AniList, and MAL.
//!
//! Owns `ImportListService::start_provider_oauth`. Does *not* own polling/grant minting
//! (`oauth::poll`) or token refresh (`oauth::grants`, `trakt_oauth.rs`).
//! Invariants: prefers direct Trakt BYO credentials when configured and binds every pending
//! session to `actor_user_id` and `provider` with a bounded TTL.

use chrono::Utc;
use marquee_domain::{ImportListProviderType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::media_servers::PlexTvClient;
use secrecy::SecretString;
use uuid::Uuid;

use super::{
    ImportListOAuthStart, PLEX_PIN_EXPIRES_SECS, PLEX_PIN_POLL_INTERVAL_SECS,
    PendingProviderOAuth, PendingProviderOAuthState,
};
use crate::error::CoreError;
use crate::import_lists::ImportListService;

impl ImportListService {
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
                let pin = PlexTvClient::new(
                    self.http.clone(),
                    marquee_integrations::media_servers::DEFAULT_PLEX_TV_BASE_URL,
                    &client_identifier,
                )
                .create_pin()
                .await
                .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
                let expires_at =
                    Utc::now() + chrono::Duration::seconds(PLEX_PIN_EXPIRES_SECS as i64);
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
                    let expires_at =
                        Utc::now() + chrono::Duration::seconds(code.expires_in as i64);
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
                format!(
                    "Provider '{}' does not support OAuth sign-in",
                    provider.as_str()
                ),
                Some("provider"),
            )),
        }
    }
}
