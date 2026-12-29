//! DTOs, inputs, and status enums for the user invitations sidecar (`invites`).
//!
//! Owns `InviteStatus`, `UserInviteView`, `PublicInvitePreview`, `CreateInviteInput`, and
//! `AcceptLocalInviteInput`. Does *not* own invite persistence (`invites::service`), redemption
//! workflows (`invites::redeem`), or Core IAM user/role DTOs (`iam`).
//! Invariants: custom `Debug` impls redact plaintext invite codes and passwords.

use std::fmt;

use chrono::{DateTime, Utc};
use secrecy::SecretString;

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

#[derive(Clone, Serialize, Deserialize)]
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
    #[serde(default)]
    pub target_plex_id: Option<String>,
    #[serde(default)]
    pub target_plex_username: Option<String>,
    #[serde(default)]
    pub target_plex_email: Option<String>,
}

impl fmt::Debug for UserInviteView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserInviteView")
            .field("id", &self.id)
            .field("code", &self.code.as_ref().map(|_| "[REDACTED]"))
            .field("label", &self.label)
            .field("role_id", &self.role_id)
            .field("role_name", &self.role_name)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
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
    #[serde(default)]
    pub target_plex_username: Option<String>,
    #[serde(default)]
    pub target_plex_email: Option<String>,
    #[serde(default)]
    pub is_plex_targeted: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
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
    /// Optional Plex account ID to bind this invite to a specific Plex user (enforces `max_uses = 1`).
    #[serde(default)]
    pub target_plex_id: Option<String>,
    #[serde(default)]
    pub target_plex_username: Option<String>,
    #[serde(default)]
    pub target_plex_email: Option<String>,
    /// Optional recipient email address for sending the invitation via outbound SMTP.
    #[serde(default)]
    pub email: Option<String>,
    /// When `true`, enqueues an outbound invitation email via `OUTBOX_TOPIC_INVITE_EMAIL`.
    #[serde(default)]
    pub send_email: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone)]
pub struct AcceptLocalInviteInput {
    pub username: String,
    pub email: Option<String>,
    pub password: SecretString,
}

impl fmt::Debug for AcceptLocalInviteInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptLocalInviteInput")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}
