mod redeem;
mod service;
mod types;

use std::sync::Arc;
use std::time::Duration;

use marquee_db::DbPools;
use marquee_integrations::http::HttpClientFactory;
use moka::future::Cache;

use crate::auth::AuthService;
use crate::crypto::SecretKey;
use crate::external_auth::ExternalAuthService;
use crate::settings::SettingsService;

pub use types::{
    AcceptLocalInviteInput, CreateInviteInput, InviteStatus, PublicInvitePreview, UserInviteView,
};

const DEFAULT_PLEX_API_BASE: &str = "https://plex.tv";

/// Canonical AEAD associated data for encrypting/decrypting `user_invites.code_enc`.
pub fn user_invite_code_aad(invite_id: i64) -> String {
    format!("user_invites:{invite_id}:code")
}

#[derive(Clone)]
pub(super) struct PendingPlexInvitePin {
    pub invite_code_hash: String,
    pub code: String,
    pub client_identifier: String,
    pub api_base_url: String,
}

#[derive(Clone)]
pub struct InviteService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) auth: AuthService,
    pub(super) external_auth: ExternalAuthService,
    pub(super) settings: SettingsService,
    pub(super) http: HttpClientFactory,
    pub(super) plex_invite_pins: Cache<i64, PendingPlexInvitePin>,
    pub(super) plex_api_base: String,
}

impl InviteService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        auth: AuthService,
        external_auth: ExternalAuthService,
        settings: SettingsService,
        http: HttpClientFactory,
    ) -> Self {
        Self {
            db,
            secret_key,
            auth,
            external_auth,
            settings,
            http,
            plex_invite_pins: Cache::builder()
                .max_capacity(500)
                .time_to_live(Duration::from_secs(600))
                .build(),
            plex_api_base: DEFAULT_PLEX_API_BASE.to_string(),
        }
    }

    /// Override the Plex API base URL (intended for integration tests using wiremock).
    pub fn with_plex_api_base(mut self, base_url: impl Into<String>) -> Self {
        self.plex_api_base = base_url.into().trim_end_matches('/').to_string();
        self
    }
}
