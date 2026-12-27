//! Typed DTOs and redacted `Debug` implementations for Marquee's Metadata Relay OAuth Broker.
//!
//! Owns capability flags, start/poll responses, and token bundles returned by
//! [`super::RelayOAuthClient`]. Does *not* own HTTP transport (`relay_oauth::mod`) or DB storage
//! (`marquee-core::import_lists`).
//! Invariant: all access tokens, refresh tokens, `request_token`, `device_code`, `state`, and
//! `poll_secret` values are wrapped in `SecretString` or redacted inside `Debug`.

use std::fmt;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::http::redact_url_secrets;
use crate::metadata::TraktOAuthToken;

/// Capability flags returned by `GET {relay}/oauth/providers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RelayOAuthProviders {
    #[serde(default)]
    pub trakt: bool,
    #[serde(default)]
    pub tmdb: bool,
    #[serde(default)]
    pub simkl: bool,
    #[serde(default)]
    pub anilist: bool,
    #[serde(default)]
    pub mal: bool,
    #[serde(default)]
    pub mdblist: bool,
}

/// Generic OAuth token bundle returned by relay poll/refresh endpoints.
#[derive(Clone)]
pub struct RelayOAuthToken {
    pub access_token: SecretString,
    pub refresh_token: Option<SecretString>,
    pub expires_in: Option<i64>,
    pub token_type: Option<String>,
}

impl fmt::Debug for RelayOAuthToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayOAuthToken")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .finish()
    }
}

/// Start response for `POST /oauth/tmdb/start`.
#[derive(Clone)]
pub struct RelayTmdbStart {
    pub request_token: SecretString,
    pub authorize_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for RelayTmdbStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayTmdbStart")
            .field("request_token", &"[REDACTED]")
            .field("authorize_url", &redact_url_secrets(&self.authorize_url))
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Poll outcome for `POST /oauth/tmdb/poll`.
#[derive(Clone)]
pub enum RelayTmdbPollResult {
    Pending,
    Expired,
    Authorized {
        access_token: SecretString,
        account_id: String,
    },
}

impl fmt::Debug for RelayTmdbPollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelayTmdbPollResult::Pending"),
            Self::Expired => f.write_str("RelayTmdbPollResult::Expired"),
            Self::Authorized { account_id, .. } => f
                .debug_struct("RelayTmdbPollResult::Authorized")
                .field("access_token", &"[REDACTED]")
                .field("account_id", account_id)
                .finish(),
        }
    }
}

/// Start response for `POST /oauth/simkl/pin/start`.
#[derive(Debug, Clone)]
pub struct RelaySimklPinStart {
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Poll outcome for `POST /oauth/simkl/pin/poll`.
#[derive(Clone)]
pub enum RelaySimklPollResult {
    Pending,
    Expired,
    Authorized {
        access_token: SecretString,
        client_id: Option<String>,
    },
}

impl fmt::Debug for RelaySimklPollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelaySimklPollResult::Pending"),
            Self::Expired => f.write_str("RelaySimklPollResult::Expired"),
            Self::Authorized { client_id, .. } => f
                .debug_struct("RelaySimklPollResult::Authorized")
                .field("access_token", &"[REDACTED]")
                .field("client_id", &client_id.as_ref().map(|_| "[SET]"))
                .finish(),
        }
    }
}

/// Start response for `POST /oauth/mdblist/device/code`.
#[derive(Clone)]
pub struct RelayMdbListDeviceStart {
    pub device_code: SecretString,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

impl fmt::Debug for RelayMdbListDeviceStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayMdbListDeviceStart")
            .field("device_code", &"[REDACTED]")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Start response for `POST /oauth/{anilist,mal}/start`.
#[derive(Clone)]
pub struct RelayCallbackStart {
    pub state: String,
    pub poll_secret: SecretString,
    pub authorize_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

fn redact_url_query(raw: &str) -> String {
    let base = raw.split('#').next().unwrap_or(raw);
    match base.split_once('?') {
        Some((prefix, _)) => format!("{}?[REDACTED]", redact_url_secrets(prefix)),
        None => redact_url_secrets(base),
    }
}

impl fmt::Debug for RelayCallbackStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayCallbackStart")
            .field("state", &"[REDACTED]")
            .field("poll_secret", &"[REDACTED]")
            .field("authorize_url", &redact_url_query(&self.authorize_url))
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish()
    }
}

/// Normalized poll outcome for MDBList, AniList, and MyAnimeList.
#[derive(Debug, Clone)]
pub enum RelayOAuthPollResult {
    Pending,
    SlowDown,
    Denied,
    Expired,
    Authorized(RelayOAuthToken),
}

/// Poll outcome for Trakt PKCE (`POST /oauth/trakt/poll`).
#[derive(Clone)]
pub enum RelayTraktPkcePollResult {
    Pending,
    Denied,
    Expired,
    Authorized {
        token: TraktOAuthToken,
        client_id: Option<String>,
    },
}

impl fmt::Debug for RelayTraktPkcePollResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => f.write_str("RelayTraktPkcePollResult::Pending"),
            Self::Denied => f.write_str("RelayTraktPkcePollResult::Denied"),
            Self::Expired => f.write_str("RelayTraktPkcePollResult::Expired"),
            Self::Authorized { client_id, .. } => f
                .debug_struct("RelayTraktPkcePollResult::Authorized")
                .field("token", &"[REDACTED]")
                .field("client_id", &client_id.as_ref().map(|_| "[SET]"))
                .finish(),
        }
    }
}
