//! Media server connectivity tests and Plex PIN discovery orchestration.
//!
//! Owns `test_connection`, `test_unsaved`, `create_plex_pin`, and `poll_plex_pin` on
//! [`MediaServerService`]. Does *not* own server CRUD (`service.rs`) or outbox refresh dispatch
//! (`refresh.rs`).
//! Invariants: all outbound HTTP calls execute outside DB write transactions and redact secrets
//! via `redact_secrets_in_text`.

use chrono::Utc;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::ExposeSecret;

use marquee_db::entities::media_servers;
use marquee_domain::MediaServerId;
use marquee_integrations::http::{redact_secrets_in_text, same_url_origin};
use marquee_integrations::media_servers::{
    MediaServerConfig, MediaServerContext, MediaServerTestResult, build_media_server_client,
    plex_discovery::{
        PlexDiscoveryPinError, PlexDiscoveryPollResponse, PlexPinResponse, create_discovery_pin,
        poll_discovery_pin,
    },
};

use crate::error::CoreError;

use super::MediaServerService;
use super::types::SaveMediaServerInput;

impl MediaServerService {
    pub async fn test_connection(&self, id: MediaServerId) -> Result<MediaServerTestResult, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let client_id = self.instance_client_id().await?;
        let client = self.build_client(&row, client_id)?;
        let res = client.test().await;
        let now = Utc::now().fixed_offset();

        match res {
            Ok(info) => {
                let sname = info.server_name.clone();
                let sver = info.server_version.clone();
                let machine_id = info
                    .machine_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 128)
                    .map(str::to_string);
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let sname = sname.clone();
                        let sver = sver.clone();
                        let machine_id = machine_id.clone();
                        Box::pin(async move {
                            if let Some(m) = media_servers::Entity::find_by_id(id.as_i64()).one(tx).await? {
                                let mut am: media_servers::ActiveModel = m.into();
                                am.server_name = Set(Some(sname));
                                am.server_version = Set(Some(sver));
                                if let Some(mid) = machine_id {
                                    am.machine_id = Set(Some(mid));
                                }
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_synced_at = Set(Some(now));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        media_server_id = id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server test success status"
                    );
                }
                Ok(info)
            }
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                if let Err(db_err) = self
                    .db
                    .write_tx(|tx| {
                        let safe_err = safe_err.clone();
                        Box::pin(async move {
                            if let Some(m) = media_servers::Entity::find_by_id(id.as_i64()).one(tx).await? {
                                let mut am: media_servers::ActiveModel = m.into();
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(Some(safe_err));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await
                {
                    tracing::warn!(
                        media_server_id = id.as_i64(),
                        error = %db_err,
                        "Failed to persist media server test error status"
                    );
                }
                Err(CoreError::External(safe_err))
            }
        }
    }

    pub async fn test_unsaved(
        &self,
        input: SaveMediaServerInput,
        existing_id: Option<MediaServerId>,
        actor_user_id: Option<&str>,
    ) -> Result<MediaServerTestResult, CoreError> {
        let (_name, base_url) = Self::validate_input(&input)?;
        let resolved_incoming = self
            .resolve_incoming_token(actor_user_id, &input)
            .await?
            .filter(|s| !s.expose_secret().is_empty());

        let token = match (resolved_incoming, existing_id) {
            (Some(tok), _) => tok,
            (None, Some(id)) => {
                let existing = media_servers::Entity::find_by_id(id.as_i64())
                    .one(self.db.read().conn())
                    .await?
                    .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
                let has_stored_token = existing
                    .api_token_enc
                    .as_deref()
                    .is_some_and(|s| !s.is_empty());
                if has_stored_token && !same_url_origin(&existing.base_url, &base_url) {
                    return Err(CoreError::validation(
                        "Changing media server base_url origin requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                if has_stored_token && existing.server_type != input.server_type.as_str() {
                    return Err(CoreError::validation(
                        "Testing media server with a different server_type requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                if has_stored_token && !existing.allow_insecure_tls && input.allow_insecure_tls {
                    return Err(CoreError::validation(
                        "Enabling allow_insecure_tls requires providing a new api_token",
                        Some("api_token"),
                    ));
                }
                let stored = self.decrypt_token_for_id(existing.id, existing.api_token_enc.as_deref())?;
                if stored.expose_secret().is_empty() {
                    return Err(CoreError::validation(
                        "API token is required to test connection",
                        Some("api_token"),
                    ));
                }
                stored
            }
            (None, None) => {
                return Err(CoreError::validation(
                    "API token is required to test connection",
                    Some("api_token"),
                ));
            }
        };

        let client_id = self.instance_client_id().await?;
        let client = build_media_server_client(
            MediaServerConfig {
                server_type: input.server_type,
                base_url,
                api_token: token,
                allow_insecure_tls: input.allow_insecure_tls,
                path_mappings: input.path_mappings,
            },
            MediaServerContext::new(self.http.clone(), client_id),
        );
        client
            .test()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn create_plex_pin(&self, user_id: &str) -> Result<PlexPinResponse, CoreError> {
        let client_id = self.instance_client_id().await?;
        create_discovery_pin(
            &self.http,
            &self.plex_discovery,
            user_id,
            &self.plex_api_base,
            &client_id,
        )
        .await
        .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }

    pub async fn poll_plex_pin(
        &self,
        user_id: &str,
        pin_id: i64,
    ) -> Result<PlexDiscoveryPollResponse, CoreError> {
        poll_discovery_pin(&self.http, &self.plex_discovery, user_id, pin_id)
            .await
            .map_err(|e| {
                if let Some(pin_err) = e.downcast_ref::<PlexDiscoveryPinError>() {
                    return match pin_err {
                        PlexDiscoveryPinError::UnknownOrExpired
                        | PlexDiscoveryPinError::AlreadyConsumed => {
                            CoreError::NotFound(pin_err.to_string())
                        }
                        PlexDiscoveryPinError::WrongUser => {
                            CoreError::Forbidden(pin_err.to_string())
                        }
                    };
                }
                CoreError::External(redact_secrets_in_text(&e.to_string()))
            })
    }
}
