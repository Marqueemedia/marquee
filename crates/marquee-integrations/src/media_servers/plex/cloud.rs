//! Unified Plex.tv Cloud API client (`PlexTvClient`) and admin discovery store (`PlexDiscoveryStore`).
//!
//! Owns all outbound HTTP communication with `https://plex.tv`:
//! - Strong PIN OAuth creation & polling (`POST /api/v2/pins?strong=true`, `GET /api/v2/pins/{id}`)
//! - Authenticated user profile (`GET /api/v2/user`)
//! - Server discovery & access verification (`GET /api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1`)
//! - Shared friend & Plex Home user directory (`GET /api/users`, `GET /api/v2/home/users`)
//!
//! Does *not* own PMS local library refreshes (`media_servers::plex`), Plex Discover Watchlist
//! (`media_servers::plex::watchlist`), or Marquee IAM/session issuance (`marquee-core::external_auth`).
//!
//! # Protocol Quirks & Invariants
//! - Sends consistent `X-Plex-Product`, `X-Plex-Version`, `X-Plex-Client-Identifier`,
//!   `X-Plex-Platform`, and `X-Plex-Device` headers on every request.
//! - Never passes `X-Plex-Token` in query strings; never uses retired `/api/v2/friends` or
//!   legacy `/users/sign_in.json`.
//! - Ranks local HTTPS connections (`*.plex.direct`) above local HTTP so Plex servers with
//!   "Secure connections: Required" connect cleanly out of the box.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use moka::future::Cache;
use reqwest::StatusCode;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use url::form_urlencoded;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, read_limited_text,
    reject_cloud_metadata_url,
};

pub(crate) const PLEX_PRODUCT: &str = "Marquee";
pub(crate) const PLEX_PLATFORM: &str = "Linux";
pub(crate) const PLEX_DEVICE: &str = "Server";

pub(crate) fn apply_plex_headers(
    req: reqwest::RequestBuilder,
    accept: &str,
    client_identifier: &str,
    auth_token: Option<&str>,
) -> reqwest::RequestBuilder {
    let req = req
        .header("Accept", accept)
        .header("X-Plex-Product", PLEX_PRODUCT)
        .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
        .header("X-Plex-Client-Identifier", client_identifier)
        .header("X-Plex-Platform", PLEX_PLATFORM)
        .header("X-Plex-Device", PLEX_DEVICE);
    match auth_token {
        Some(tok) => req.header("X-Plex-Token", tok),
        None => req,
    }
}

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

/// Typed error returned by [`PlexTvClient`] calls.
#[derive(Debug, thiserror::Error)]
pub enum PlexTvError {
    #[error("{0}")]
    Unauthorized(String),
    #[error("{message}")]
    Forbidden {
        reason: &'static str,
        message: String,
    },
    #[error("{0}")]
    External(String),
}

#[derive(Clone)]
struct PendingPlexPin {
    user_id: String,
    code: String,
    client_identifier: String,
    api_base_url: String,
}

#[derive(Clone)]
struct DiscoveredPlexSession {
    user_id: String,
    account_auth_token: SecretString,
    client_identifier: String,
    api_base_url: String,
    /// Map of `machine_id` -> server-specific `access_token` (or account token fallback).
    server_tokens: HashMap<String, SecretString>,
    /// Map of `machine_id` -> discovered connection URIs (used to bind token resolution to discovered origins).
    server_uris: HashMap<String, Vec<String>>,
}

/// Short-lived in-memory store for admin Plex PIN OAuth + server discovery.
/// Keeps Plex access tokens on the server side so the browser only handles opaque discovery tokens.
#[derive(Clone)]
pub struct PlexDiscoveryStore {
    pins: Cache<i64, PendingPlexPin>,
    sessions: Cache<String, DiscoveredPlexSession>,
}

impl PlexDiscoveryStore {
    pub fn new() -> Self {
        let pins = Cache::builder()
            .max_capacity(500)
            .time_to_live(Duration::from_secs(600))
            .build();
        let sessions = Cache::builder()
            .max_capacity(500)
            .time_to_live(Duration::from_secs(900))
            .build();
        Self { pins, sessions }
    }

    pub async fn resolve_token(
        &self,
        user_id: &str,
        discovery_token: &str,
        machine_id: Option<&str>,
    ) -> Option<String> {
        let session = self.sessions.get(discovery_token).await?;
        if session.user_id != user_id {
            return None;
        }
        if let Some(mid) = machine_id.map(str::trim).filter(|s| !s.is_empty()) {
            return session
                .server_tokens
                .get(mid)
                .map(|s| s.expose_secret().to_string());
        }
        Some(session.account_auth_token.expose_secret().to_string())
    }

    /// Resolves a server token along with the discovered connection URIs for `machine_id`
    /// so callers can enforce that `base_url` matches a discovered Plex origin.
    pub async fn resolve_token_with_uris(
        &self,
        user_id: &str,
        discovery_token: &str,
        machine_id: &str,
    ) -> Option<(String, Vec<String>)> {
        let mid = machine_id.trim();
        if mid.is_empty() {
            return None;
        }
        let session = self.sessions.get(discovery_token).await?;
        if session.user_id != user_id {
            return None;
        }
        let token = session
            .server_tokens
            .get(mid)?
            .expose_secret()
            .to_string();
        let uris = session.server_uris.get(mid).cloned().unwrap_or_default();
        Some((token, uris))
    }

    pub async fn resolve_account_session(
        &self,
        user_id: &str,
        discovery_token: &str,
    ) -> Option<(SecretString, String, String)> {
        let session = self.sessions.get(discovery_token).await?;
        if session.user_id != user_id {
            return None;
        }
        Some((
            session.account_auth_token,
            session.client_identifier,
            session.api_base_url,
        ))
    }
}

impl Default for PlexDiscoveryStore {
    fn default() -> Self {
        Self::new()
    }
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
struct PlexPinApiResponse {
    id: i64,
    code: String,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexPinPollApiResponse {
    #[serde(default)]
    auth_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexResourceConnectionApi {
    uri: String,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    relay: bool,
    #[serde(default)]
    protocol: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlexResourceApi {
    #[serde(default)]
    name: String,
    client_identifier: String,
    #[serde(default)]
    provides: String,
    #[serde(default)]
    product_version: String,
    #[serde(default)]
    owned: bool,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    connections: Vec<PlexResourceConnectionApi>,
}

#[derive(Debug, Deserialize)]
struct PlexHomeUsersResponse {
    #[serde(default)]
    users: Vec<PlexHomeUserApi>,
}

#[derive(Debug, Deserialize)]
struct PlexHomeUserApi {
    id: i64,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    thumb: Option<String>,
    #[serde(default)]
    admin: bool,
    #[serde(default)]
    restricted: bool,
}

/// Unified client for Plex.tv cloud endpoints (PIN OAuth, user profile, resources, and users).
#[derive(Clone)]
pub struct PlexTvClient {
    http: HttpClientFactory,
    api_base_url: String,
    client_identifier: String,
}

impl PlexTvClient {
    pub fn new(
        http: HttpClientFactory,
        api_base_url: impl Into<String>,
        client_identifier: impl Into<String>,
    ) -> Self {
        Self {
            http,
            api_base_url: api_base_url.into().trim().trim_end_matches('/').to_string(),
            client_identifier: client_identifier.into(),
        }
    }

    pub fn api_base_url(&self) -> &str {
        &self.api_base_url
    }

    pub fn client_identifier(&self) -> &str {
        &self.client_identifier
    }

    /// Creates a strong Plex OAuth PIN (`POST /api/v2/pins?strong=true`).
    pub async fn create_pin(&self) -> std::result::Result<PlexPinCreated, PlexTvError> {
        reject_cloud_metadata_url(&self.api_base_url)
            .map_err(|e| PlexTvError::External(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{}/api/v2/pins?strong=true", self.api_base_url);
        let res = apply_plex_headers(
            client.post(&url),
            "application/json",
            &self.client_identifier,
            None,
        )
        .send()
        .await
        .map_err(|e| PlexTvError::External(format!("Plex PIN request failed: {}", e.without_url())))?;

        if !res.status().is_success() {
            return Err(PlexTvError::External(format!(
                "Plex PIN creation failed (HTTP {})",
                res.status()
            )));
        }
        let pin: PlexPinApiResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex PIN JSON: {e}")))?;

        let mut qs = form_urlencoded::Serializer::new(String::new());
        qs.append_pair("clientID", &self.client_identifier)
            .append_pair("code", &pin.code)
            .append_pair("context[device][product]", PLEX_PRODUCT);
        let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

        Ok(PlexPinCreated {
            id: pin.id,
            code: pin.code,
            auth_url,
            expires_in: pin.expires_in,
        })
    }

    /// Polls a pending Plex OAuth PIN (`GET /api/v2/pins/{pin_id}?code={code}`) and returns
    /// `Some(SecretString)` once authorized.
    pub async fn poll_pin(
        &self,
        pin_id: i64,
        code: &str,
    ) -> std::result::Result<Option<SecretString>, PlexTvError> {
        reject_cloud_metadata_url(&self.api_base_url)
            .map_err(|e| PlexTvError::External(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{}/api/v2/pins/{pin_id}", self.api_base_url);
        let res = apply_plex_headers(
            client.get(&url).query(&[("code", code)]),
            "application/json",
            &self.client_identifier,
            None,
        )
        .send()
        .await
        .map_err(|e| PlexTvError::External(format!("Plex PIN poll failed: {}", e.without_url())))?;

        if !res.status().is_success() {
            return Err(PlexTvError::External(format!(
                "Plex PIN poll returned HTTP {}",
                res.status()
            )));
        }
        let poll: PlexPinPollApiResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex PIN poll JSON: {e}")))?;
        Ok(poll
            .auth_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| SecretString::from(s.to_string())))
    }

    /// Fetches the authenticated Plex.tv user profile (`GET /api/v2/user`).
    pub async fn fetch_user(
        &self,
        auth_token: &str,
    ) -> std::result::Result<PlexUserProfile, PlexTvError> {
        reject_cloud_metadata_url(&self.api_base_url)
            .map_err(|e| PlexTvError::External(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let url = format!("{}/api/v2/user", self.api_base_url);
        let res = apply_plex_headers(
            client.get(&url),
            "application/json",
            &self.client_identifier,
            Some(auth_token),
        )
        .send()
        .await
        .map_err(|e| PlexTvError::External(format!("Plex user lookup failed: {}", e.without_url())))?;

        if !res.status().is_success() {
            return Err(PlexTvError::Unauthorized(format!(
                "Plex user endpoint returned HTTP {}",
                res.status()
            )));
        }
        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex user JSON: {e}")))
    }

    /// Verifies that `auth_token` has access to at least one configured allowed Plex server
    /// (`GET /api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1`).
    /// Fails closed when `require_server_access == true` and `raw_allowed_machine_ids` is empty.
    pub async fn verify_server_access(
        &self,
        auth_token: &str,
        require_server_access: bool,
        raw_allowed_machine_ids: &[String],
    ) -> std::result::Result<(), PlexTvError> {
        let allowed_machine_ids: Vec<&str> = raw_allowed_machine_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();

        if !require_server_access && allowed_machine_ids.is_empty() {
            return Ok(());
        }
        if require_server_access && allowed_machine_ids.is_empty() {
            return Err(PlexTvError::Forbidden {
                reason: "no_allowed_servers_configured",
                message: "Plex server access verification requires at least one allowed Plex server to be configured in Auth Settings"
                    .to_string(),
            });
        }

        reject_cloud_metadata_url(&self.api_base_url)
            .map_err(|e| PlexTvError::External(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(false, None)
            .await
            .map_err(|e| PlexTvError::External(e.to_string()))?;

        let resources_url = format!(
            "{}/api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1",
            self.api_base_url
        );
        let rres = apply_plex_headers(
            client.get(&resources_url),
            "application/json",
            &self.client_identifier,
            Some(auth_token),
        )
        .send()
        .await
        .map_err(|e| {
            PlexTvError::External(format!("Plex resources lookup failed: {}", e.without_url()))
        })?;
        if !rres.status().is_success() {
            return Err(PlexTvError::Forbidden {
                reason: "resources_lookup_failed",
                message: format!(
                    "Unable to verify Plex server access (HTTP {})",
                    rres.status()
                ),
            });
        }
        let resources: Vec<PlexResourceApi> = read_limited_json(rres, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| PlexTvError::External(format!("Invalid Plex resources JSON: {e}")))?;

        let server_ids: Vec<&str> = resources
            .iter()
            .filter(|r| {
                r.provides
                    .split(',')
                    .any(|p| p.trim().eq_ignore_ascii_case("server"))
            })
            .map(|r| r.client_identifier.trim())
            .filter(|s| !s.is_empty())
            .collect();

        let allowed = allowed_machine_ids.iter().any(|target| {
            server_ids
                .iter()
                .any(|sid| sid.eq_ignore_ascii_case(target))
        });
        if !allowed {
            return Err(PlexTvError::Forbidden {
                reason: "server_not_allowed",
                message: "Plex account does not have access to an allowed Plex server".to_string(),
            });
        }
        Ok(())
    }

    async fn fetch_raw_resources(&self, auth_token: &str) -> Result<Vec<PlexResourceApi>> {
        reject_cloud_metadata_url(&self.api_base_url)?;
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let resources_url = format!(
            "{}/api/v2/resources?includeHttps=1&includeRelay=1&includeIPv6=1",
            self.api_base_url
        );
        let res = apply_plex_headers(
            client.get(&resources_url),
            "application/json",
            &self.client_identifier,
            Some(auth_token),
        )
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to discover Plex servers")?;

        if !res.status().is_success() {
            bail!("Plex server discovery failed (HTTP {})", res.status());
        }

        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid JSON from Plex resources")
    }
}

/// Start a Plex PIN OAuth flow for discovering and connecting a Plex Media Server.
pub async fn create_discovery_pin(
    http: &HttpClientFactory,
    store: &PlexDiscoveryStore,
    user_id: &str,
    api_base_url: &str,
    client_identifier: &str,
) -> Result<PlexPinResponse> {
    let plex = PlexTvClient::new(http.clone(), api_base_url, client_identifier);
    let pin = plex.create_pin().await.map_err(|e| anyhow::anyhow!("{e}"))?;

    store
        .pins
        .insert(
            pin.id,
            PendingPlexPin {
                user_id: user_id.to_string(),
                code: pin.code.clone(),
                client_identifier: plex.client_identifier().to_string(),
                api_base_url: plex.api_base_url().to_string(),
            },
        )
        .await;

    Ok(PlexPinResponse {
        pin_id: pin.id,
        code: pin.code,
        auth_url: pin.auth_url,
    })
}

/// Typed client/state errors returned by [`poll_discovery_pin`] so callers can distinguish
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

/// Poll a previously created discovery PIN and, once authorized, fetch the user's Plex Media Servers.
pub async fn poll_discovery_pin(
    http: &HttpClientFactory,
    store: &PlexDiscoveryStore,
    user_id: &str,
    pin_id: i64,
) -> Result<PlexDiscoveryPollResponse> {
    let Some(pending) = store.pins.get(&pin_id).await else {
        return Err(PlexDiscoveryPinError::UnknownOrExpired.into());
    };

    if pending.user_id != user_id {
        return Err(PlexDiscoveryPinError::WrongUser.into());
    }

    let plex = PlexTvClient::new(http.clone(), &pending.api_base_url, &pending.client_identifier);
    let Some(auth_token_sec) = plex
        .poll_pin(pin_id, &pending.code)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?
    else {
        return Ok(PlexDiscoveryPollResponse::Pending);
    };

    // Atomically consume the authorized PIN before fetching resources so concurrent polls
    // cannot mint duplicate discovery sessions (MED-4).
    if store.pins.remove(&pin_id).await.is_none() {
        return Err(PlexDiscoveryPinError::AlreadyConsumed.into());
    }

    let auth_token = auth_token_sec.expose_secret().to_string();
    let resources = plex.fetch_raw_resources(&auth_token).await?;

    let mut server_tokens = HashMap::new();
    let mut server_uris = HashMap::new();
    let mut servers = Vec::new();

    for resource in resources {
        let is_server = resource
            .provides
            .split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("server"));
        if !is_server {
            continue;
        }

        let effective_token = resource
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&auth_token)
            .to_string();
        server_tokens.insert(
            resource.client_identifier.clone(),
            SecretString::from(effective_token),
        );

        let mut seen_uris = Vec::new();
        let mut connections: Vec<DiscoveredPlexConnection> = Vec::new();
        for conn in resource.connections {
            let uri = conn.uri.trim().trim_end_matches('/').to_string();
            let has_embedded_creds = url::Url::parse(&uri)
                .map(|u| !u.username().is_empty() || u.password().is_some())
                .unwrap_or(true);
            if uri.is_empty()
                || uri.chars().any(char::is_control)
                || has_embedded_creds
                || seen_uris.contains(&uri)
                || reject_cloud_metadata_url(&uri).is_err()
            {
                continue;
            }
            seen_uris.push(uri.clone());
            let protocol = if conn.protocol.trim().is_empty() {
                if uri.starts_with("https://") {
                    "https".to_string()
                } else {
                    "http".to_string()
                }
            } else {
                conn.protocol.to_ascii_lowercase()
            };
            connections.push(DiscoveredPlexConnection {
                uri,
                local: conn.local,
                relay: conn.relay,
                protocol,
            });
        }

        // Prefer local non-relay connections first, then remote non-relay, then relay;
        // prefer HTTPS over HTTP in all tiers so servers with "Secure connections: Required" work.
        connections.sort_by_key(|c| {
            let tier = match (c.local, c.relay) {
                (true, false) => 0u8,
                (false, false) => 1u8,
                (_, true) => 2u8,
            };
            let proto_rank = u8::from(c.protocol != "https");
            (tier, proto_rank)
        });

        server_uris.insert(
            resource.client_identifier.clone(),
            connections.iter().map(|c| c.uri.clone()).collect(),
        );
        servers.push(DiscoveredPlexServer {
            name: resource.name,
            machine_id: resource.client_identifier,
            product_version: resource.product_version,
            owned: resource.owned,
            connections,
        });
    }

    servers.sort_by(|a, b| {
        b.owned
            .cmp(&a.owned)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    let discovery_token = Uuid::new_v4().to_string();
    store
        .sessions
        .insert(
            discovery_token.clone(),
            DiscoveredPlexSession {
                user_id: user_id.to_string(),
                account_auth_token: auth_token_sec,
                client_identifier: pending.client_identifier,
                api_base_url: pending.api_base_url,
                server_tokens,
                server_uris,
            },
        )
        .await;

    Ok(PlexDiscoveryPollResponse::Authenticated {
        discovery_token,
        servers,
    })
}

/// Discovers the `clientIdentifier` (`machine_id`) of the first Plex server accessible with
/// `auth_token`, preferring servers owned by the token holder.
pub async fn discover_owned_machine_id(
    http: &HttpClientFactory,
    api_base_url: &str,
    client_identifier: &str,
    auth_token: &str,
) -> Result<Option<String>> {
    let plex = PlexTvClient::new(http.clone(), api_base_url, client_identifier);
    let resources = plex.fetch_raw_resources(auth_token).await?;

    let mut fallback: Option<String> = None;
    for r in resources {
        if !r
            .provides
            .split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("server"))
        {
            continue;
        }
        let mid = r.client_identifier.trim();
        if mid.is_empty() {
            continue;
        }
        if r.owned {
            return Ok(Some(mid.to_string()));
        }
        if fallback.is_none() {
            fallback = Some(mid.to_string());
        }
    }

    Ok(fallback)
}

/// Fetches the Plex server owner and all shared Plex users who have access to `machine_id`,
/// using the server-side token from a short-lived `PlexDiscoveryStore` session.
pub async fn fetch_server_users(
    http: &HttpClientFactory,
    store: &PlexDiscoveryStore,
    user_id: &str,
    discovery_token: &str,
    machine_id: &str,
) -> Result<Vec<DiscoveredPlexUser>> {
    let Some((auth_token, client_identifier, api_base_url)) =
        store.resolve_account_session(user_id, discovery_token).await
    else {
        bail!("Plex discovery session expired. Please sign in with Plex again.");
    };

    fetch_server_users_with_token(
        http,
        &api_base_url,
        &client_identifier,
        auth_token.expose_secret(),
        machine_id,
    )
    .await
}

/// Fetches the Plex server owner and all shared Plex users who have access to `machine_id`,
/// using a directly supplied Plex authentication token.
pub async fn fetch_server_users_with_token(
    http: &HttpClientFactory,
    api_base_url: &str,
    client_identifier: &str,
    auth_token: &str,
    machine_id: &str,
) -> Result<Vec<DiscoveredPlexUser>> {
    let target_machine = machine_id.trim();
    if target_machine.is_empty() {
        bail!("Plex Server Machine ID is required");
    }

    let base = api_base_url.trim_end_matches('/');
    reject_cloud_metadata_url(base)?;
    let client = http.get_or_build_no_redirects(false, None).await?;

    let mut users: Vec<DiscoveredPlexUser> = Vec::new();
    let mut seen_ids = HashSet::new();

    // 1. Fetch the authenticated Plex account (server owner).
    let owner_url = format!("{base}/api/v2/user");
    let owner_res = apply_plex_headers(
        client.get(&owner_url),
        "application/json",
        client_identifier,
        Some(auth_token),
    )
    .send()
    .await
    .map_err(|e| e.without_url())
    .context("Failed to fetch Plex account profile")?;

    if owner_res.status() == StatusCode::UNAUTHORIZED {
        bail!("Plex token was rejected (HTTP 401)");
    }

    if owner_res.status().is_success() {
        match read_limited_json::<PlexUserProfile>(owner_res, DEFAULT_MAX_RESPONSE_BYTES).await {
            Ok(owner) => {
                let plex_id = owner.id.to_string();
                let username = owner
                    .username
                    .or(owner.title)
                    .or_else(|| {
                        owner
                            .email
                            .as_deref()
                            .and_then(|e| e.split('@').next().map(str::to_string))
                    })
                    .unwrap_or_else(|| format!("plex_{plex_id}"));
                seen_ids.insert(plex_id.clone());
                users.push(DiscoveredPlexUser {
                    plex_id,
                    username,
                    email: owner.email.filter(|s| !s.trim().is_empty()),
                    thumb: owner.thumb.filter(|s| !s.trim().is_empty()),
                    is_owner: true,
                });
            }
            Err(err) => {
                tracing::warn!(error = %err, "Failed parsing Plex owner profile JSON from /api/v2/user");
            }
        }
    } else {
        tracing::warn!(
            status = %owner_res.status(),
            "Plex /api/v2/user request returned non-success status"
        );
    }

    // 2. Fetch shared Plex users via /api/users (XML) and filter to those with access to `target_machine`.
    let shared_url = format!("{base}/api/users");
    let shared_res = apply_plex_headers(
        client.get(&shared_url),
        "application/xml",
        client_identifier,
        Some(auth_token),
    )
    .send()
    .await
    .map_err(|e| e.without_url())
    .context("Failed to fetch Plex shared users")?;

    if shared_res.status().is_success() {
        let xml = match read_limited_text(shared_res, DEFAULT_MAX_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(err) => {
                tracing::warn!(error = %err, "Failed reading Plex shared users XML body");
                String::new()
            }
        };
        for shared in parse_plex_shared_users_xml(&xml, target_machine) {
            if seen_ids.insert(shared.plex_id.clone()) {
                users.push(shared);
            }
        }
    } else {
        tracing::warn!(
            status = %shared_res.status(),
            "Plex /api/users request returned non-success status"
        );
    }

    // 3. Fetch Plex Home / managed / family users via /api/v2/home/users (JSON).
    let home_url = format!("{base}/api/v2/home/users");
    match apply_plex_headers(
        client.get(&home_url),
        "application/json",
        client_identifier,
        Some(auth_token),
    )
    .send()
    .await
    {
        Ok(home_res) if home_res.status().is_success() => {
            match read_limited_json::<PlexHomeUsersResponse>(home_res, DEFAULT_MAX_RESPONSE_BYTES)
                .await
            {
                Ok(home_data) => {
                    for hu in home_data.users {
                        let has_login_handle = hu
                            .username
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty())
                            || hu.email.as_deref().is_some_and(|s| !s.trim().is_empty());
                        if !hu.admin && (hu.restricted || !has_login_handle) {
                            continue;
                        }
                        let plex_id = hu.id.to_string();
                        if !seen_ids.insert(plex_id.clone()) {
                            continue;
                        }
                        let username = hu
                            .username
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .or_else(|| {
                                hu.title
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .or_else(|| {
                                hu.email
                                    .as_deref()
                                    .and_then(|e| e.split('@').next())
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            })
                            .unwrap_or_else(|| format!("plex_{plex_id}"));
                        users.push(DiscoveredPlexUser {
                            plex_id,
                            username,
                            email: hu
                                .email
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty()),
                            thumb: hu
                                .thumb
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty()),
                            is_owner: hu.admin,
                        });
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Failed parsing Plex /api/v2/home/users JSON");
                }
            }
        }
        Ok(home_res) => {
            tracing::warn!(
                status = %home_res.status(),
                "Plex /api/v2/home/users request returned non-success status"
            );
        }
        Err(err) => {
            tracing::warn!(
                error = %err.without_url(),
                "Failed querying Plex /api/v2/home/users"
            );
        }
    }

    users.sort_by(|a, b| {
        b.is_owner
            .cmp(&a.is_owner)
            .then_with(|| a.username.to_ascii_lowercase().cmp(&b.username.to_ascii_lowercase()))
    });

    Ok(users)
}

fn parse_plex_shared_users_xml(xml: &str, target_machine_id: &str) -> Vec<DiscoveredPlexUser> {
    use quick_xml::{Reader, XmlVersion, events::Event};

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut out = Vec::new();

    struct PendingUser {
        plex_id: String,
        username: String,
        email: Option<String>,
        thumb: Option<String>,
        has_target_server: bool,
    }

    let mut current: Option<PendingUser> = None;

    let read_attr = |e: &quick_xml::events::BytesStart<'_>, name: &str| -> Option<String> {
        for attr in e.attributes().flatten() {
            let key = attr.key.as_ref();
            if key.eq_ignore_ascii_case(name) {
                return attr
                    .normalized_value(XmlVersion::Implicit1_0)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|s| !s.is_empty());
            }
        }
        None
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let tag = qname.as_ref();
                if tag.eq_ignore_ascii_case("User") {
                    if let Some(id) = read_attr(e, "id") {
                        let is_restricted = read_attr(e, "restricted")
                            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                        let raw_username = read_attr(e, "username");
                        let email = read_attr(e, "email");
                        let is_home = read_attr(e, "home").as_deref() == Some("1");
                        if is_restricted || (is_home && raw_username.is_none() && email.is_none()) {
                            current = None;
                            continue;
                        }
                        let username = raw_username
                            .or_else(|| read_attr(e, "title"))
                            .or_else(|| {
                                email
                                    .as_deref()
                                    .and_then(|em| em.split('@').next().map(str::to_string))
                            })
                            .unwrap_or_else(|| format!("plex_{id}"));
                        current = Some(PendingUser {
                            plex_id: id,
                            username,
                            email,
                            thumb: read_attr(e, "thumb"),
                            has_target_server: is_home,
                        });
                    }
                } else if tag.eq_ignore_ascii_case("Server")
                    && let Some(ref mut user) = current
                    && read_attr(e, "machineIdentifier")
                        .is_some_and(|m| m.eq_ignore_ascii_case(target_machine_id))
                {
                    user.has_target_server = true;
                }
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let tag = qname.as_ref();
                if tag.eq_ignore_ascii_case("User") {
                    let is_restricted = read_attr(e, "restricted")
                        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                    let raw_username = read_attr(e, "username");
                    let email = read_attr(e, "email");
                    if !is_restricted
                        && (raw_username.is_some() || email.is_some())
                        && read_attr(e, "home").as_deref() == Some("1")
                        && let Some(id) = read_attr(e, "id")
                        && out.len() < 10_000
                    {
                        let username = raw_username
                            .or_else(|| read_attr(e, "title"))
                            .or_else(|| {
                                email
                                    .as_deref()
                                    .and_then(|em| em.split('@').next().map(str::to_string))
                            })
                            .unwrap_or_else(|| format!("plex_{id}"));
                        out.push(DiscoveredPlexUser {
                            plex_id: id,
                            username,
                            email,
                            thumb: read_attr(e, "thumb"),
                            is_owner: false,
                        });
                    }
                } else if tag.eq_ignore_ascii_case("Server")
                    && let Some(ref mut user) = current
                    && read_attr(e, "machineIdentifier")
                        .is_some_and(|m| m.eq_ignore_ascii_case(target_machine_id))
                {
                    user.has_target_server = true;
                }
            }
            Ok(Event::End(ref e)) => {
                if e.name().as_ref().eq_ignore_ascii_case("User")
                    && let Some(u) = current.take()
                    && u.has_target_server
                    && out.len() < 10_000
                {
                    out.push(DiscoveredPlexUser {
                        plex_id: u.plex_id,
                        username: u.username,
                        email: u.email,
                        thumb: u.thumb,
                        is_owner: false,
                    });
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                tracing::warn!(error = %e, "Malformed XML in Plex shared users response");
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    out
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn resolve_token_does_not_fallback_to_account_token_for_unknown_machine_id() {
        let store = PlexDiscoveryStore::new();
        let mut server_tokens = HashMap::new();
        server_tokens.insert(
            "machine-1".to_string(),
            SecretString::from("server-scoped-token"),
        );
        let mut server_uris = HashMap::new();
        server_uris.insert(
            "machine-1".to_string(),
            vec!["https://192-168-1-50.plex.direct:32400".to_string()],
        );
        store
            .sessions
            .insert(
                "disc-1".to_string(),
                DiscoveredPlexSession {
                    user_id: "user-a".to_string(),
                    account_auth_token: SecretString::from("full-account-token"),
                    client_identifier: "marquee-test".to_string(),
                    api_base_url: "https://plex.tv".to_string(),
                    server_tokens,
                    server_uris,
                },
            )
            .await;

        assert_eq!(
            store
                .resolve_token("user-a", "disc-1", Some("machine-1"))
                .await
                .as_deref(),
            Some("server-scoped-token")
        );
        assert_eq!(
            store
                .resolve_token_with_uris("user-a", "disc-1", "machine-1")
                .await,
            Some((
                "server-scoped-token".to_string(),
                vec!["https://192-168-1-50.plex.direct:32400".to_string()]
            ))
        );
        assert_eq!(
            store
                .resolve_token("user-a", "disc-1", Some("unknown-machine"))
                .await,
            None
        );
        assert_eq!(
            store.resolve_token("user-a", "disc-1", None).await.as_deref(),
            Some("full-account-token")
        );
        assert_eq!(
            store
                .resolve_token("user-b", "disc-1", Some("machine-1"))
                .await,
            None
        );
    }

    #[tokio::test]
    async fn discovery_ranks_local_https_above_local_http_and_passes_include_ipv6() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/pins"))
            .and(header("X-Plex-Client-Identifier", "persistent-id"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": 101,
                "code": "ABCD",
                "expiresIn": 900
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/pins/101"))
            .and(header("X-Plex-Client-Identifier", "persistent-id"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 101,
                "code": "ABCD",
                "authToken": "tok-1"
            })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/resources"))
            .and(query_param("includeHttps", "1"))
            .and(query_param("includeRelay", "1"))
            .and(query_param("includeIPv6", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "name": "Home Plex",
                "clientIdentifier": "mach-1",
                "provides": "server",
                "productVersion": "1.41.0",
                "owned": true,
                "connections": [
                    { "uri": "http://192.168.1.50:32400", "local": true, "relay": false, "protocol": "http" },
                    { "uri": "https://192-168-1-50.plex.direct:32400", "local": true, "relay": false, "protocol": "https" },
                    { "uri": "https://relay.plex.direct:443", "local": false, "relay": true, "protocol": "https" }
                ]
            }])))
            .mount(&srv)
            .await;

        let http = HttpClientFactory::new_default();
        let store = PlexDiscoveryStore::new();
        let pin = create_discovery_pin(&http, &store, "u1", &srv.uri(), "persistent-id")
            .await
            .unwrap();
        let poll = poll_discovery_pin(&http, &store, "u1", pin.pin_id)
            .await
            .unwrap();
        let PlexDiscoveryPollResponse::Authenticated { servers, .. } = poll else {
            panic!("expected Authenticated");
        };
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].connections[0].uri,
            "https://192-168-1-50.plex.direct:32400",
            "local HTTPS must rank ahead of local HTTP for Secure Connections: Required servers"
        );
        assert_eq!(servers[0].connections[1].uri, "http://192.168.1.50:32400");
    }

    #[test]
    fn parse_plex_shared_users_xml_includes_home_users_and_shared_friends() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<MediaContainer friendlyName="myPlex" identifier="com.plexapp.plugins.myplex">
  <User id="101" title="Alice" username="alice_plex" email="alice@example.test" home="0">
    <Server id="1" machineIdentifier="MACHINE-ABC" />
  </User>
  <User id="102" title="Bob" username="bob_plex" email="bob@example.test" home="0">
    <Server id="2" machineIdentifier="OTHER-MACHINE" />
  </User>
  <User id="103" title="Kids Profile" home="1" />
  <User id="104" title="Partner" username="partner" home="1"></User>
</MediaContainer>"#;
        let parsed = parse_plex_shared_users_xml(xml, "machine-abc");
        let ids: Vec<&str> = parsed.iter().map(|u| u.plex_id.as_str()).collect();
        assert_eq!(ids, vec!["101", "104"]);
        assert_eq!(parsed[1].username, "partner");
    }
}
