use chrono::{DateTime, Utc};
use marquee_domain::{
    QuotaOverrideSpec, RoleId, UserId, UserInviteId, UserProfileGrantOverrideSpec,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InviteStatus {
    Active,
    UsedUp,
    Expired,
    Revoked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserInviteView {
    pub id: UserInviteId,
    /// Raw invite code (decrypted from DB) — populated only while the invite is `Active`.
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
    pub status: InviteStatus,
    pub created_by_user_id: Option<UserId>,
    pub created_by_username: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicInvitePreview {
    pub valid: bool,
    pub status: InviteStatus,
    pub label: Option<String>,
    pub role_name: String,
    pub allow_local: bool,
    pub allow_plex: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub remaining_uses: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateInviteInput {
    #[serde(default)]
    pub label: Option<String>,
    /// Target role ID; defaults to the built-in `Requester` role when omitted.
    #[serde(default)]
    pub role_id: Option<RoleId>,
    #[serde(default = "default_true")]
    pub allow_local: bool,
    #[serde(default = "default_true")]
    pub allow_plex: bool,
    #[serde(default)]
    pub profile_overrides: Vec<UserProfileGrantOverrideSpec>,
    #[serde(default)]
    pub quota_override: QuotaOverrideSpec,
    #[serde(default)]
    pub plex_auto_request_movies: bool,
    #[serde(default)]
    pub plex_auto_request_tv: bool,
    /// `None` = unlimited uses, `Some(n)` = max `n` redemptions (`n >= 1`).
    #[serde(default)]
    pub max_uses: Option<i32>,
    /// Optional expiration offset in hours (`1..=8760`). `None` = never expires.
    #[serde(default)]
    pub expires_in_hours: Option<i64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct AcceptLocalInviteInput {
    pub username: String,
    pub email: Option<String>,
    pub password: String,
}
