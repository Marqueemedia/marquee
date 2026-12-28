//! Public invite status calculation and privacy-safe unauthenticated preview (`ReadDb` only).
//!
//! Owns `compute_invite_status` and `InviteService::preview_invite`.
//! Does *not* own invite CRUD (`invites::service`) or redemption (`invites::redeem`).
//! Invariants: never exposes email addresses on public previews, and strips `label`, `role_name`,
//! and `target_plex_username` whenever an invite is not `Active`.

use chrono::Utc;
use marquee_db::entities::user_invites;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

use super::{InviteService, verify_inviter_authority_conn};
use super::types::{InviteStatus, PublicInvitePreview};
use crate::auth::ROLE_REQUESTER;
use crate::crypto::sha256_hex;
use crate::error::CoreError;
use crate::iam::IamService;
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};

pub(super) fn compute_invite_status(
    row: &user_invites::Model,
    now: chrono::DateTime<Utc>,
) -> InviteStatus {
    if row.revoked_at.is_some() {
        return InviteStatus::Revoked;
    }
    if let Some(exp) = row.expires_at
        && exp.with_timezone(&Utc) <= now
    {
        return InviteStatus::Expired;
    }
    if let Some(max_u) = row.max_uses
        && row.uses_count >= max_u
    {
        return InviteStatus::UsedUp;
    }
    InviteStatus::Active
}

impl InviteService {
    /// Public invite validation & preview (`ReadDb` only). Never exposes email addresses;
    /// strips `label`, `role_name`, and `target_plex_username` for non-active invites.
    pub async fn preview_invite(&self, raw_code: &str) -> Result<PublicInvitePreview, CoreError> {
        let code = raw_code.trim();
        if code.is_empty() || code.len() > 128 {
            return Err(CoreError::NotFound("Invite not found".into()));
        }
        let hash = sha256_hex(code);
        let conn = self.db.read().conn();
        let Some(row) = user_invites::Entity::find()
            .filter(user_invites::Column::CodeHash.eq(&hash))
            .one(conn)
            .await?
        else {
            return Err(CoreError::NotFound("Invite not found".into()));
        };

        let role_name = IamService::get_role_summary_conn(conn, row.role_id)
            .await?
            .map(|r| r.name)
            .unwrap_or_else(|| ROLE_REQUESTER.to_string());
        let mut status = compute_invite_status(&row, Utc::now());
        if status == InviteStatus::Active {
            let req_settings: RequestSettings = self
                .settings
                .config_store()
                .get_json::<RequestSettings>(CONFIG_KEY_REQUESTS_SETTINGS)
                .await?
                .map(|(_, cfg)| cfg)
                .unwrap_or_default();
            if !verify_inviter_authority_conn(conn, &req_settings, &row).await? {
                status = InviteStatus::Revoked;
            }
        }
        let remaining_uses = row.max_uses.map(|m| (m - row.uses_count).max(0));

        let auth_cfg = self.settings.get_auth().await?.settings;
        let is_plex_targeted = row.target_plex_id.is_some();
        let allow_local = row.allow_local && auth_cfg.local_auth_enabled && !is_plex_targeted;
        let allow_plex = row.allow_plex && auth_cfg.plex.enabled;
        let is_active = status == InviteStatus::Active;

        Ok(PublicInvitePreview {
            valid: is_active && (allow_local || allow_plex),
            status,
            label: if is_active { row.label } else { None },
            role_name: if is_active { role_name } else { String::new() },
            allow_local,
            allow_plex,
            expires_at: row.expires_at.map(|dt| dt.with_timezone(&Utc)),
            remaining_uses,
            target_plex_username: if is_active {
                row.target_plex_username
            } else {
                None
            },
            target_plex_email: None,
            is_plex_targeted,
        })
    }
}
