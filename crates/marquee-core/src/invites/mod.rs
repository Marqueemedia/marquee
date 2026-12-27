//! Shareable user invite sidecar (creation, listing, preview, local & Plex redemption, email dispatch, role delete guard).
//!
//! Owns `InviteService`, `InviteEmailOutboxHandler` (`email.rs`), and `InviteRoleDeleteGuard`
//! (registered on Core `IamService` via `RoleDeleteGuard` so Core `iam/` never imports `user_invites`).

mod email;
mod preview;
mod redeem;
mod service;
mod types;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use marquee_db::{DbPools, PgLockExt};
use marquee_db::entities::user_invites;
use marquee_integrations::http::HttpClientFactory;
use moka::future::Cache;
use sea_orm::{ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder};
use secrecy::SecretString;

use crate::auth::AuthService;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::external_auth::ExternalAuthService;
use crate::hooks::RoleDeleteGuard;
use crate::settings::SettingsService;

pub use email::InviteEmailOutboxHandler;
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
    pub poll_nonce: SecretString,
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

/// Sidecar [`RoleDeleteGuard`] implementation protecting active invites and cleaning up
/// inactive/expired invites atomically when a custom role is deleted.
pub struct InviteRoleDeleteGuard;

#[async_trait]
impl RoleDeleteGuard for InviteRoleDeleteGuard {
    async fn before_role_delete_tx(
        &self,
        tx: &DatabaseTransaction,
        role_id: i64,
    ) -> Result<(), CoreError> {
        let now = Utc::now();
        let role_invites = user_invites::Entity::find()
            .filter(user_invites::Column::RoleId.eq(role_id))
            .order_by_asc(user_invites::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        let has_active_invite = role_invites.iter().any(|inv| {
            inv.revoked_at.is_none()
                && inv
                    .expires_at
                    .is_none_or(|exp| exp.with_timezone(&Utc) > now)
                && inv.max_uses.is_none_or(|m| inv.uses_count < m)
        });
        if has_active_invite {
            return Err(CoreError::Conflict(
                "Cannot delete role while active invites reference it. Revoke those invites first."
                    .to_string(),
            ));
        }
        if !role_invites.is_empty() {
            user_invites::Entity::delete_many()
                .filter(user_invites::Column::RoleId.eq(role_id))
                .exec(tx)
                .await?;
        }
        Ok(())
    }
}
