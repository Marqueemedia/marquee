//! Unified OAuth start and poll flows for Import Lists.
//!
//! Owns DTOs ([`ImportListOAuthStart`], [`ImportListOAuthPoll`]), pending/grant structs, and
//! re-exports from `oauth::{discovery, grants, start, poll}`. Does *not* own Trakt list
//! browsing (`trakt_oauth.rs`) or DB list CRUD (`service.rs`).
//! Invariant: plaintext OAuth tokens are never returned to browsers; Simkl preserves `client_id`.

mod discovery;
mod grants;
mod poll;
mod start;

use chrono::{DateTime, Utc};
use marquee_domain::{ImportListProviderType, UserId};
use secrecy::SecretString;
use secrecy::zeroize::Zeroizing;
use serde::{Deserialize, Serialize};

pub use discovery::ImportListOAuthProviders;
pub(super) use grants::{
    SimklStoredSecret, StoredOAuthTokenBundle, TmdbV4StoredSecret, is_oauth_unauthorized_error,
};

use super::ImportListService;
use crate::error::CoreError;

pub(super) const PLEX_PIN_EXPIRES_SECS: u64 = 900;
pub(super) const PLEX_PIN_POLL_INTERVAL_SECS: u64 = 2;

/// Unified OAuth start response for `POST /api/v1/import-lists/providers/{provider}/oauth/start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListOAuthStart {
    pub poll_id: String,
    /// `"device_code"` (Trakt, MDBList, Simkl) or `"browser_redirect"` (Plex, TMDB, AniList, MyAnimeList).
    pub flow_type: String,
    pub authorize_url: Option<String>,
    pub verification_url: Option<String>,
    pub user_code: Option<String>,
    pub expires_in: u64,
    pub interval: u64,
}

/// Unified OAuth poll response for `POST /api/v1/import-lists/providers/{provider}/oauth/poll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportListOAuthPoll {
    /// `"pending"`, `"slow_down"`, `"authorized"`, `"expired"`, or `"denied"`.
    pub status: String,
    pub grant_id: Option<String>,
    pub account_id: Option<String>,
    pub username: Option<String>,
}

#[derive(Clone)]
pub(super) enum PendingProviderOAuthState {
    Plex {
        pin_id: i64,
        code: String,
        client_identifier: String,
    },
    TraktDirect {
        device_code: SecretString,
    },
    TraktRelayPkce {
        state: String,
        poll_secret: SecretString,
    },
    Tmdb {
        request_token: SecretString,
    },
    Simkl {
        user_code: String,
    },
    MdbList {
        device_code: SecretString,
    },
    Callback {
        relay_provider: &'static str,
        state: String,
        poll_secret: SecretString,
    },
}

#[derive(Clone)]
pub(super) struct PendingProviderOAuth {
    pub actor_user_id: UserId,
    pub provider: ImportListProviderType,
    pub state: PendingProviderOAuthState,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone)]
pub(super) struct AuthorizedProviderOAuthGrant {
    pub actor_user_id: UserId,
    pub provider: ImportListProviderType,
    pub secret_plain: Zeroizing<String>,
}

impl ImportListService {
    pub(super) async fn require_relay_oauth_client(
        &self,
    ) -> Result<marquee_integrations::lists::RelayOAuthClient, CoreError> {
        self.settings.relay_oauth_client().await?.ok_or_else(|| {
            CoreError::validation(
                "Marquee Metadata Relay is disabled; enable Use Marquee Relay in Settings → Metadata to use 1-click OAuth",
                Some("use_marquee_relay"),
            )
        })
    }
}
