//! Media server integration service root and shared runtime context.
//!
//! Owns [`MediaServerService`] construction, `plex_discovery`, `instance_client_id`, and
//! `get_connection_info`, re-exporting `service`, `testing`, `refresh`, and `types`.
//! Does *not* own provider HTTP protocol quirks (`marquee-integrations::media_servers`) or
//! external user federation (`external_auth/`).
//! Invariants: all outbound media server HTTP calls run outside DB write transactions.

mod refresh;
mod service;
mod testing;
mod types;

pub use refresh::MediaServerOutboxHandler;
pub(crate) use types::{MEDIA_SERVER_TOKEN_AAD, MediaServerConnectionInfo, media_server_row_aad};
pub use types::{MediaServerRefreshOutcome, MediaServerView, SaveMediaServerInput};

use std::str::FromStr;
use std::sync::Arc;

use sea_orm::EntityTrait;

use marquee_db::{DbPools, entities::media_servers};
use marquee_domain::{MediaServerId, MediaServerType};
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::media_servers::{MediaServerSectionCache, PlexDiscoveryStore};

use crate::config_store::ConfigStore;
use crate::error::CoreError;

use types::decrypt_media_server_token;

const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";

#[derive(Clone)]
pub struct MediaServerService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<crate::crypto::SecretKey>,
    pub(super) http: HttpClientFactory,
    config_store: Option<ConfigStore>,
    pub(super) plex_discovery: PlexDiscoveryStore,
    pub(super) section_cache: MediaServerSectionCache,
    pub(super) plex_api_base: String,
}

impl MediaServerService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<crate::crypto::SecretKey>,
        http: HttpClientFactory,
    ) -> Self {
        Self {
            db,
            secret_key,
            http,
            config_store: None,
            plex_discovery: PlexDiscoveryStore::new(),
            section_cache: MediaServerSectionCache::new(),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
        }
    }

    pub fn with_config_store(mut self, config_store: ConfigStore) -> Self {
        self.config_store = Some(config_store);
        self
    }

    pub fn with_plex_api_base(mut self, base: impl Into<String>) -> Self {
        self.plex_api_base = base.into().trim_end_matches('/').to_string();
        self
    }

    pub fn plex_discovery(&self) -> &PlexDiscoveryStore {
        &self.plex_discovery
    }

    pub(super) async fn instance_client_id(&self) -> Result<String, CoreError> {
        crate::config_store::get_or_create_instance_client_id_db(
            &self.db,
            self.config_store.as_ref(),
        )
        .await
    }

    /// Loads decrypted read-only connection metadata for a configured media server.
    pub(crate) async fn get_connection_info(
        &self,
        id: MediaServerId,
    ) -> Result<MediaServerConnectionInfo, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let server_type = MediaServerType::from_str(&row.server_type).map_err(|_| {
            CoreError::validation(
                format!("Unsupported media server type '{}'", row.server_type),
                Some("server_type"),
            )
        })?;
        let api_token =
            decrypt_media_server_token(&self.secret_key, row.id, row.api_token_enc.as_deref())?;
        Ok(MediaServerConnectionInfo {
            id: MediaServerId::new(row.id),
            name: row.name,
            server_type,
            base_url: row.base_url,
            allow_insecure_tls: row.allow_insecure_tls,
            api_token,
        })
    }
}
