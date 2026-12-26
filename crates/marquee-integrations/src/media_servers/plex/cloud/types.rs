//! Shared DTOs and error types for Plex.tv cloud API and discovery workflows.
//!
//! Owns [`PlexPinResponse`], [`PlexPinCreated`], [`PlexUserProfile`], [`PlexTvError`],
//! [`PlexDiscoveryPinError`], [`DiscoveredPlexServer`], [`DiscoveredPlexUser`], and wire structs.
//! Does *not* own HTTP transport (`plex::cloud::client`) or session caching (`plex::cloud::discovery`).
//! Invariant: `PlexDiscoveryPollResponse::Debug` redacts `discovery_token`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlexPinResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
}

/// Strong PIN created via `POST /api/v2/pins?strong=true` (shared across login, linking,
/// invite onboarding, and server discovery).
#[derive(Debug, Clone)]
pub struct PlexPinCreated {
    pub id: i64,
    pub code: String,
    pub auth_url: String,
    pub expires_in: Option<u64>,
}

/// Authenticated Plex.tv account profile returned by `GET /api/v2/user`.
#[derive(Debug, Clone, Deserialize)]
pub struct PlexUserProfile {
    pub id: i64,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub thumb: Option<String>,
}

/// Typed error returned by [`super::PlexTvClient`] calls.
#[derive(Debug, thiserror::Error)]
pub enum PlexTvError {
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    PinExpired(String),
    #[error("{message}")]
    Forbidden {
        reason: &'static str,
        message: String,
    },
    #[error("{0}")]
    External(String),
}

/// Typed client/state errors returned by [`super::poll_discovery_pin`] so callers can distinguish
/// unknown/expired or cross-user PINs (`404`/`403`) from upstream Plex.tv outages (`503`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PlexDiscoveryPinError {
    #[error("Plex sign-in PIN is unknown or expired. Please start again.")]
    UnknownOrExpired,
    #[error("Plex sign-in PIN belongs to another user")]
    WrongUser,
    #[error("Plex sign-in PIN has already been consumed or expired")]
    AlreadyConsumed,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoveredPlexConnection {
    pub uri: String,
    pub local: bool,
    pub relay: bool,
    pub protocol: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoveredPlexServer {
    pub name: String,
    pub machine_id: String,
    pub product_version: String,
    pub owned: bool,
    pub connections: Vec<DiscoveredPlexConnection>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoveredPlexUser {
    pub plex_id: String,
    pub username: String,
    pub email: Option<String>,
    pub thumb: Option<String>,
    pub is_owner: bool,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum PlexDiscoveryPollResponse {
    Pending,
    Authenticated {
        discovery_token: String,
        servers: Vec<DiscoveredPlexServer>,
    },
}

impl std::fmt::Debug for PlexDiscoveryPollResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => write!(f, "PlexDiscoveryPollResponse::Pending"),
            Self::Authenticated { servers, .. } => f
                .debug_struct("PlexDiscoveryPollResponse::Authenticated")
                .field("discovery_token", &"[REDACTED]")
                .field("servers", servers)
                .finish(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlexPinApiResponse {
    pub(super) id: i64,
    pub(super) code: String,
    #[serde(default)]
    pub(super) expires_in: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlexPinPollApiResponse {
    #[serde(default)]
    pub(super) auth_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlexResourceConnectionApi {
    pub(super) uri: String,
    #[serde(default)]
    pub(super) local: bool,
    #[serde(default)]
    pub(super) relay: bool,
    #[serde(default)]
    pub(super) protocol: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlexResourceApi {
    #[serde(default)]
    pub(super) name: String,
    pub(super) client_identifier: String,
    #[serde(default)]
    pub(super) provides: String,
    #[serde(default)]
    pub(super) product_version: String,
    #[serde(default)]
    pub(super) owned: bool,
    #[serde(default)]
    pub(super) access_token: Option<String>,
    #[serde(default)]
    pub(super) connections: Vec<PlexResourceConnectionApi>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PlexHomeUsersResponse {
    #[serde(default)]
    pub(super) users: Vec<PlexHomeUserApi>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PlexHomeUserApi {
    pub(super) id: i64,
    #[serde(default)]
    pub(super) username: Option<String>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) email: Option<String>,
    #[serde(default)]
    pub(super) thumb: Option<String>,
    #[serde(default)]
    pub(super) admin: bool,
    #[serde(default)]
    pub(super) restricted: bool,
}
