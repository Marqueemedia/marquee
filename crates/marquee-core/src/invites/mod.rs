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
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter,
    QueryOrder, Set,
};
use secrecy::SecretString;

use crate::auth::AuthService;
use crate::config_store::ConfigStore;
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::external_auth::ExternalAuthService;
use crate::hooks::{IamLifecycleHook, RoleDeleteGuard};
use crate::iam::IamService;
use crate::requests::{
    CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings, ensure_actor_can_grant_request_policy_conn,
};
use crate::settings::SettingsService;
use marquee_domain::UserId;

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
/// inactive/expired/authority-lost invites atomically when a custom role is deleted.
pub struct InviteRoleDeleteGuard {
    config_store: ConfigStore,
}

impl InviteRoleDeleteGuard {
    pub fn new(config_store: ConfigStore) -> Self {
        Self { config_store }
    }
}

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
        let req_settings: RequestSettings = self
            .config_store
            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .unwrap_or_default();
        let mut has_active_invite = false;
        for inv in &role_invites {
            let time_and_use_active = inv.revoked_at.is_none()
                && inv
                    .expires_at
                    .is_none_or(|exp| exp.with_timezone(&Utc) > now)
                && inv.max_uses.is_none_or(|m| inv.uses_count < m);
            if time_and_use_active
                && verify_inviter_authority_conn(tx, &req_settings, inv).await?
            {
                has_active_invite = true;
                break;
            }
        }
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

/// Returns `Ok(true)` when an invite's creator still exists, is active (non-disabled), and still
/// holds sufficient RBAC + request-policy authority for the invite's **current** role and overrides.
/// Propagates genuine DB/internal errors instead of treating them as revoked invites.
pub(super) async fn verify_inviter_authority_conn<C: ConnectionTrait>(
    conn: &C,
    req_settings: &RequestSettings,
    invite: &user_invites::Model,
) -> Result<bool, CoreError> {
    let Some(ref creator_str) = invite.created_by_user_id else {
        return Ok(false);
    };
    let Ok(creator_uid) = creator_str.parse::<UserId>() else {
        return Ok(false);
    };
    let Some(creator) = IamService::load_active_principal_conn(conn, creator_uid).await? else {
        return Ok(false);
    };
    let Some(role) = IamService::get_role_summary_conn(conn, invite.role_id).await? else {
        return Ok(false);
    };
    if !creator.is_effective_admin() {
        if !creator.has_permission("system.users") && !creator.has_permission("requests.manage") {
            return Ok(false);
        }
        let Some((profile_overrides, quota_override)) = service::parse_invite_overrides(
            &invite.profile_overrides_json,
            &invite.quota_override_json,
        ) else {
            return Ok(false);
        };
        if !service::actor_can_manage_invite_privileges(
            &creator,
            Some(&role),
            &profile_overrides,
            &quota_override,
        ) {
            return Ok(false);
        }
        match ensure_actor_can_grant_request_policy_conn(
            conn,
            &creator,
            req_settings,
            Some(invite.role_id),
            role.effective_permissions.contains("requests.auto_approve"),
            &[],
            &profile_overrides,
            quota_override,
        )
        .await
        {
            Ok(()) => {}
            Err(CoreError::Forbidden(_)) => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

async fn revoke_invite_row_tx(
    tx: &DatabaseTransaction,
    row: user_invites::Model,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> Result<(), CoreError> {
    let mut am: user_invites::ActiveModel = row.into();
    am.revoked_at = Set(Some(now));
    am.code_enc = Set(None);
    am.updated_at = Set(now);
    am.update(tx).await?;
    Ok(())
}

/// Sidecar [`IamLifecycleHook`] revoking active invites whose creator is deleted, disabled,
/// demoted, or loses authority over a role after `update_role`.
pub struct InviteIamLifecycleHook {
    config_store: ConfigStore,
}

impl InviteIamLifecycleHook {
    pub fn new(config_store: ConfigStore) -> Self {
        Self { config_store }
    }
}

#[async_trait]
impl IamLifecycleHook for InviteIamLifecycleHook {
    async fn before_user_deleted_tx(
        &self,
        tx: &DatabaseTransaction,
        user_id: UserId,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let active = user_invites::Entity::find()
            .filter(user_invites::Column::CreatedByUserId.eq(user_id.to_string()))
            .filter(user_invites::Column::RevokedAt.is_null())
            .order_by_asc(user_invites::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        for inv in active {
            revoke_invite_row_tx(tx, inv, now).await?;
        }
        Ok(())
    }

    async fn after_user_updated_tx(
        &self,
        tx: &DatabaseTransaction,
        user_id: UserId,
        disabled: bool,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let active = user_invites::Entity::find()
            .filter(user_invites::Column::CreatedByUserId.eq(user_id.to_string()))
            .filter(user_invites::Column::RevokedAt.is_null())
            .order_by_asc(user_invites::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        let req_settings: RequestSettings = self
            .config_store
            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .unwrap_or_default();
        for inv in active {
            if disabled || !verify_inviter_authority_conn(tx, &req_settings, &inv).await? {
                revoke_invite_row_tx(tx, inv, now).await?;
            }
        }
        Ok(())
    }

    async fn after_role_updated_tx(
        &self,
        tx: &DatabaseTransaction,
        role_id: i64,
    ) -> Result<(), CoreError> {
        let now = Utc::now().fixed_offset();
        let active = user_invites::Entity::find()
            .filter(user_invites::Column::RoleId.eq(role_id))
            .filter(user_invites::Column::RevokedAt.is_null())
            .order_by_asc(user_invites::Column::Id)
            .lock_exclusive_pg(tx)
            .all(tx)
            .await?;
        let req_settings: RequestSettings = self
            .config_store
            .get_json_tx(tx, CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .unwrap_or_default();
        for inv in active {
            if !verify_inviter_authority_conn(tx, &req_settings, &inv).await? {
                revoke_invite_row_tx(tx, inv, now).await?;
            }
        }
        Ok(())
    }
}
