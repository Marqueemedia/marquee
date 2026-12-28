//! OpenAPI wire DTOs for `/api/v1/invites/*` admin invite management.
//!
//! Owns `InviteStatusDto`, `InviteEmailStatusResponse`, `UserInviteResponse`, and `CreateInviteBody`.
//! Does *not* own public invite preview/redemption DTOs (`routes::auth`) or handlers (`super::invites`).
//! Invariants: `UserInviteResponse`'s manual `Debug` impl redacts decrypted invite codes.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_core::{InviteStatus, UserInviteView};
use marquee_domain::{
    QuotaOverrideSpec, RoleId, UserId, UserInviteId, UserProfileGrantOverrideSpec,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InviteStatusDto {
    Active,
    UsedUp,
    Expired,
    Revoked,
}

impl From<InviteStatus> for InviteStatusDto {
    fn from(v: InviteStatus) -> Self {
        match v {
            InviteStatus::Active => Self::Active,
            InviteStatus::UsedUp => Self::UsedUp,
            InviteStatus::Expired => Self::Expired,
            InviteStatus::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InviteEmailStatusResponse {
    pub smtp_configured: bool,
    pub public_url_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct UserInviteResponse {
    pub id: UserInviteId,
    pub code: Option<String>,
    pub label: Option<String>,
    pub role_id: RoleId,
    pub role_name: String,
    pub allow_local: bool,
    pub allow_plex: bool,
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    pub quota_override: QuotaOverrideSpec,
    pub plex_auto_request_movies: bool,
    pub plex_auto_request_tv: bool,
    pub max_uses: Option<i32>,
    pub uses_count: i32,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub status: InviteStatusDto,
    pub created_by_user_id: Option<UserId>,
    pub created_by_username: Option<String>,
    pub created_at: DateTime<Utc>,
    pub target_plex_id: Option<String>,
    pub target_plex_username: Option<String>,
    pub target_plex_email: Option<String>,
}

impl std::fmt::Debug for UserInviteResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserInviteResponse")
            .field("id", &self.id)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .field("label", &self.label)
            .field("role_id", &self.role_id)
            .field("role_name", &self.role_name)
            .field("allow_local", &self.allow_local)
            .field("allow_plex", &self.allow_plex)
            .field("profile_overrides", &self.profile_overrides)
            .field("quota_override", &self.quota_override)
            .field("plex_auto_request_movies", &self.plex_auto_request_movies)
            .field("plex_auto_request_tv", &self.plex_auto_request_tv)
            .field("max_uses", &self.max_uses)
            .field("uses_count", &self.uses_count)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .field("status", &self.status)
            .field("created_by_user_id", &self.created_by_user_id)
            .field("created_by_username", &self.created_by_username)
            .field("created_at", &self.created_at)
            .field("target_plex_id", &self.target_plex_id)
            .field("target_plex_username", &self.target_plex_username)
            .field("target_plex_email", &self.target_plex_email)
            .finish()
    }
}

impl From<UserInviteView> for UserInviteResponse {
    fn from(v: UserInviteView) -> Self {
        Self {
            id: v.id,
            code: v.code,
            label: v.label,
            role_id: v.role_id,
            role_name: v.role_name,
            allow_local: v.allow_local,
            allow_plex: v.allow_plex,
            profile_overrides: v.profile_overrides,
            quota_override: v.quota_override,
            plex_auto_request_movies: v.plex_auto_request_movies,
            plex_auto_request_tv: v.plex_auto_request_tv,
            max_uses: v.max_uses,
            uses_count: v.uses_count,
            expires_at: v.expires_at,
            revoked_at: v.revoked_at,
            status: v.status.into(),
            created_by_user_id: v.created_by_user_id,
            created_by_username: v.created_by_username,
            created_at: v.created_at,
            target_plex_id: v.target_plex_id,
            target_plex_username: v.target_plex_username,
            target_plex_email: v.target_plex_email,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateInviteBody {
    pub label: Option<String>,
    pub role_id: Option<RoleId>,
    #[serde(default = "default_true_bool")]
    pub allow_local: bool,
    #[serde(default = "default_true_bool")]
    pub allow_plex: bool,
    #[serde(default)]
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    #[serde(default)]
    pub quota_override: QuotaOverrideSpec,
    #[serde(default)]
    pub plex_auto_request_movies: bool,
    #[serde(default)]
    pub plex_auto_request_tv: bool,
    pub max_uses: Option<i32>,
    pub expires_in_hours: Option<i64>,
    #[serde(default)]
    pub target_plex_id: Option<String>,
    #[serde(default)]
    pub target_plex_username: Option<String>,
    #[serde(default)]
    pub target_plex_email: Option<String>,
    /// Optional recipient email address when `send_email` is enabled.
    #[serde(default)]
    pub email: Option<String>,
    /// Send an invitation email via the configured outbound SMTP relay.
    #[serde(default)]
    pub send_email: bool,
}

fn default_true_bool() -> bool {
    true
}
