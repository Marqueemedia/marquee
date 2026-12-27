//! OpenAPI wire DTOs for `/api/v1/account/{plex,mdblist,trakt}*` self-service links.
//!
//! Owns Plex PIN, MDBList API-key, and Trakt OAuth Device Code DTOs and `From` conversions.
//! Does *not* own HTTP handlers (`super::account_links`) or token persistence (`marquee-core`).
//! Invariants: manual `Debug` impls redact `PlexLinkPinResponse.code` and `UpdateAccountMdbListBody.api_key`.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_core::{
    MdbListAccountLinkStatus, PlexAccountLinkPollResponse, PlexAccountLinkStatus,
    PlexLoginPinResponse, TraktAccountLinkStatus, TraktDeviceLinkPollOutcome, TraktDeviceLinkStart,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexAccountLinkStatusResponse {
    pub linked: bool,
    pub has_token: bool,
    pub token_stale: bool,
    pub plex_username: Option<String>,
    pub plex_email: Option<String>,
    pub token_updated_at: Option<DateTime<Utc>>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub can_remove_identity: bool,
}

impl From<PlexAccountLinkStatus> for PlexAccountLinkStatusResponse {
    fn from(v: PlexAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            has_token: v.has_token,
            token_stale: v.token_stale,
            plex_username: v.plex_username,
            plex_email: v.plex_email,
            token_updated_at: v.token_updated_at,
            last_synced_at: v.last_synced_at,
            can_remove_identity: v.can_remove_identity,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct PlexLinkPinResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
}

impl fmt::Debug for PlexLinkPinResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlexLinkPinResponse")
            .field("pin_id", &self.pin_id)
            .field("code", &"[REDACTED]")
            .field("auth_url", &"[REDACTED]")
            .finish()
    }
}

impl From<PlexLoginPinResponse> for PlexLinkPinResponse {
    fn from(v: PlexLoginPinResponse) -> Self {
        Self {
            pin_id: v.pin_id,
            code: v.code,
            auth_url: v.auth_url,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PlexLinkPollBody {
    pub pin_id: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexAccountLinkPollResponseDto {
    pub authorized: bool,
    pub status: Option<PlexAccountLinkStatusResponse>,
}

impl From<PlexAccountLinkPollResponse> for PlexAccountLinkPollResponseDto {
    fn from(v: PlexAccountLinkPollResponse) -> Self {
        Self {
            authorized: v.authorized,
            status: v.status.map(Into::into),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MdbListAccountLinkStatusResponse {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
}

impl From<MdbListAccountLinkStatus> for MdbListAccountLinkStatusResponse {
    fn from(v: MdbListAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            username: v.username,
            token_stale: v.token_stale,
            auto_request_enabled: v.auto_request_enabled,
            last_synced_at: v.last_synced_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateAccountMdbListBody {
    /// Optional personal MDBList API key. Provide to link/rotate; omit to update only `auto_request_enabled`.
    #[schema(value_type = Option<String>)]
    pub api_key: Option<secrecy::SecretString>,
    pub auto_request_enabled: Option<bool>,
}

impl fmt::Debug for UpdateAccountMdbListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateAccountMdbListBody")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("auto_request_enabled", &self.auto_request_enabled)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktAccountLinkStatusResponse {
    pub linked: bool,
    pub username: Option<String>,
    pub token_stale: bool,
    pub auto_request_enabled: bool,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub app_configured: bool,
    pub oauth_configured: bool,
}

impl From<TraktAccountLinkStatus> for TraktAccountLinkStatusResponse {
    fn from(v: TraktAccountLinkStatus) -> Self {
        Self {
            linked: v.linked,
            username: v.username,
            token_stale: v.token_stale,
            auto_request_enabled: v.auto_request_enabled,
            last_synced_at: v.last_synced_at,
            app_configured: v.app_configured,
            oauth_configured: v.oauth_configured,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktDeviceLinkStartResponse {
    pub poll_id: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl From<TraktDeviceLinkStart> for TraktDeviceLinkStartResponse {
    fn from(v: TraktDeviceLinkStart) -> Self {
        Self {
            poll_id: v.poll_id,
            user_code: v.user_code,
            verification_url: v.verification_url,
            expires_in: v.expires_in,
            interval: v.interval,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TraktDeviceLinkPollBody {
    pub poll_id: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TraktDeviceLinkPollResponse {
    pub status: String,
    pub link: Option<TraktAccountLinkStatusResponse>,
}

impl From<TraktDeviceLinkPollOutcome> for TraktDeviceLinkPollResponse {
    fn from(v: TraktDeviceLinkPollOutcome) -> Self {
        Self {
            status: v.status,
            link: v.link.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateAccountTraktBody {
    pub auto_request_enabled: bool,
}
