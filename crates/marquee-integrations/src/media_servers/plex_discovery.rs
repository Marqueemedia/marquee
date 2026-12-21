use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use moka::future::Cache;
use serde::{Deserialize, Serialize};
use url::form_urlencoded;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, read_limited_text,
    reject_cloud_metadata_url,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PlexPinResponse {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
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
    account_auth_token: String,
    client_identifier: String,
    api_base_url: String,
    /// Map of `machine_id` -> server-specific `access_token` (or account token fallback).
    server_tokens: HashMap<String, String>,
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
            return session.server_tokens.get(mid).cloned();
        }
        Some(session.account_auth_token)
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
        let token = session.server_tokens.get(mid)?.clone();
        let uris = session.server_uris.get(mid).cloned().unwrap_or_default();
        Some((token, uris))
    }

    pub async fn resolve_account_session(
        &self,
        user_id: &str,
        discovery_token: &str,
    ) -> Option<(String, String, String)> {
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

#[derive(Deserialize)]
struct PlexUserApi {
    id: i64,
    username: Option<String>,
    title: Option<String>,
    email: Option<String>,
    thumb: Option<String>,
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

/// Start a Plex PIN OAuth flow for discovering and connecting a Plex Media Server.
pub async fn create_discovery_pin(
    http: &HttpClientFactory,
    store: &PlexDiscoveryStore,
    user_id: &str,
    api_base_url: &str,
    client_identifier: &str,
) -> Result<PlexPinResponse> {
    let base = api_base_url.trim().trim_end_matches('/').to_string();
    reject_cloud_metadata_url(&base)?;
    let client = http.get_or_build_no_redirects(false, None).await?;
    let url = format!("{base}/api/v2/pins?strong=true");

    let res = client
        .post(&url)
        .header("Accept", "application/json")
        .header("X-Plex-Product", "Marquee")
        .header("X-Plex-Version", env!("CARGO_PKG_VERSION"))
        .header("X-Plex-Client-Identifier", client_identifier)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to reach Plex API")?;

    if !res.status().is_success() {
        bail!("Plex PIN creation failed (HTTP {})", res.status());
    }

    let pin: PlexPinApiResponse = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid JSON from Plex PIN endpoint")?;

    store
        .pins
        .insert(
            pin.id,
            PendingPlexPin {
                user_id: user_id.to_string(),
                code: pin.code.clone(),
                client_identifier: client_identifier.to_string(),
                api_base_url: base,
            },
        )
        .await;

    let mut qs = form_urlencoded::Serializer::new(String::new());
    qs.append_pair("clientID", client_identifier)
        .append_pair("code", &pin.code)
        .append_pair("context[device][product]", "Marquee");

    let auth_url = format!("https://app.plex.tv/auth#?{}", qs.finish());

    Ok(PlexPinResponse {
        pin_id: pin.id,
        code: pin.code,
        auth_url,
    })
}

/// Poll a previously created discovery PIN and, once authorized, fetch the user's Plex Media Servers.
pub async fn poll_discovery_pin(
    http: &HttpClientFactory,
    store: &PlexDiscoveryStore,
    user_id: &str,
    pin_id: i64,
) -> Result<PlexDiscoveryPollResponse> {
    let Some(pending) = store.pins.get(&pin_id).await else {
        bail!("Plex sign-in PIN is unknown or expired. Please start again.");
    };

    if pending.user_id != user_id {
        bail!("Plex sign-in PIN belongs to another user");
    }

    let client = http.get_or_build_no_redirects(false, None).await?;
    let pin_url = format!("{}/api/v2/pins/{pin_id}", pending.api_base_url);

    let pin_res = client
        .get(&pin_url)
        .header("Accept", "application/json")
        .header("X-Plex-Client-Identifier", &pending.client_identifier)
        .query(&[("code", pending.code.as_str())])
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to poll Plex PIN")?;

    if !pin_res.status().is_success() {
        bail!("Plex PIN check failed (HTTP {})", pin_res.status());
    }

    let pin_data: PlexPinApiResponse = read_limited_json(pin_res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid JSON from Plex PIN poll")?;

    let Some(auth_token) = pin_data.auth_token.filter(|t| !t.trim().is_empty()) else {
        return Ok(PlexDiscoveryPollResponse::Pending);
    };

    // Atomically consume the authorized PIN before fetching resources so concurrent polls
    // cannot mint duplicate discovery sessions (MED-4).
    if store.pins.remove(&pin_id).await.is_none() {
        bail!("Plex sign-in PIN has already been consumed or expired");
    }

    let resources_url = format!(
        "{}/api/v2/resources?includeHttps=1&includeRelay=1",
        pending.api_base_url
    );
    let res = client
        .get(&resources_url)
        .header("Accept", "application/json")
        .header("X-Plex-Token", &auth_token)
        .header("X-Plex-Client-Identifier", &pending.client_identifier)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to discover Plex servers")?;

    if !res.status().is_success() {
        bail!("Plex server discovery failed (HTTP {})", res.status());
    }

    let resources: Vec<PlexResourceApi> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid JSON from Plex resources")?;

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
        server_tokens.insert(resource.client_identifier.clone(), effective_token);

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

        // Prefer local non-relay connections first, then remote non-relay, then relay.
        connections.sort_by_key(|c| {
            let tier = match (c.local, c.relay) {
                (true, false) => 0u8,
                (false, false) => 1u8,
                (_, true) => 2u8,
            };
            let proto_rank = if c.local {
                u8::from(c.protocol == "https")
            } else {
                u8::from(c.protocol != "https")
            };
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
                account_auth_token: auth_token,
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
    let base = api_base_url.trim_end_matches('/');
    reject_cloud_metadata_url(base)?;
    let client = http.get_or_build_no_redirects(false, None).await?;

    let resources_url = format!("{base}/api/v2/resources?includeHttps=1&includeRelay=1");
    let res = client
        .get(&resources_url)
        .header("Accept", "application/json")
        .header("X-Plex-Token", auth_token)
        .header("X-Plex-Client-Identifier", client_identifier)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to fetch Plex server resources")?;

    if !res.status().is_success() {
        bail!("Plex resources request returned HTTP {}", res.status());
    }

    let resources: Vec<PlexResourceApi> = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .context("Invalid Plex resources JSON response")?;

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
        &auth_token,
        machine_id,
    )
    .await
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

/// Fetches the Plex server owner and all shared Plex users who have access to `machine_id`,
/// using a directly supplied Plex authentication token (e.g. from a stored Plex Auth identity
/// or configured Plex Media Server integration).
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
    let owner_res = client
        .get(&owner_url)
        .header("Accept", "application/json")
        .header("X-Plex-Token", auth_token)
        .header("X-Plex-Client-Identifier", client_identifier)
        .send()
        .await
        .map_err(|e| e.without_url())
        .context("Failed to fetch Plex account profile")?;

    if owner_res.status() == reqwest::StatusCode::UNAUTHORIZED {
        bail!("Plex token was rejected (HTTP 401)");
    }

    if owner_res.status().is_success()
        && let Ok(owner) =
            read_limited_json::<PlexUserApi>(owner_res, DEFAULT_MAX_RESPONSE_BYTES).await
    {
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

    // 2. Fetch shared Plex users via /api/users (XML) and filter to those with access to `target_machine`.
    let shared_url = format!("{base}/api/users");
    let shared_res = client
        .get(&shared_url)
        .header("Accept", "application/xml")
        .header("X-Plex-Token", auth_token)
        .header("X-Plex-Client-Identifier", client_identifier)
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
    // Plex Home users have access to the owner's server but may not appear with a `<Server>`
    // child in `/api/users` XML.
    let home_url = format!("{base}/api/v2/home/users");
    if let Ok(home_res) = client
        .get(&home_url)
        .header("Accept", "application/json")
        .header("X-Plex-Token", auth_token)
        .header("X-Plex-Client-Identifier", client_identifier)
        .send()
        .await
        && home_res.status().is_success()
        && let Ok(home_data) =
            read_limited_json::<PlexHomeUsersResponse>(home_res, DEFAULT_MAX_RESPONSE_BYTES).await
    {
        for hu in home_data.users {
            // Skip Managed / restricted Plex Home profiles that lack an independent Plex.tv account
            // (no username and no email) because they cannot authenticate via Plex OAuth PIN (MED-4).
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

    // Owner first, then alphabetical by username.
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
                        // Managed/restricted Plex Home profiles without a Plex.tv account cannot
                        // authenticate via Plex OAuth PINs (MED-4).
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
    use super::*;

    #[tokio::test]
    async fn resolve_token_does_not_fallback_to_account_token_for_unknown_machine_id() {
        let store = PlexDiscoveryStore::new();
        let mut server_tokens = HashMap::new();
        server_tokens.insert("machine-1".to_string(), "server-scoped-token".to_string());
        let mut server_uris = HashMap::new();
        server_uris.insert(
            "machine-1".to_string(),
            vec!["http://192.168.1.50:32400".to_string()],
        );
        store
            .sessions
            .insert(
                "disc-1".to_string(),
                DiscoveredPlexSession {
                    user_id: "user-a".to_string(),
                    account_auth_token: "full-account-token".to_string(),
                    client_identifier: "marquee-test".to_string(),
                    api_base_url: "https://plex.tv".to_string(),
                    server_tokens,
                    server_uris,
                },
            )
            .await;

        assert_eq!(
            store.resolve_token("user-a", "disc-1", Some("machine-1")).await.as_deref(),
            Some("server-scoped-token")
        );
        assert_eq!(
            store.resolve_token_with_uris("user-a", "disc-1", "machine-1").await,
            Some((
                "server-scoped-token".to_string(),
                vec!["http://192.168.1.50:32400".to_string()]
            ))
        );
        assert_eq!(
            store.resolve_token("user-a", "disc-1", Some("unknown-machine")).await,
            None
        );
        assert_eq!(
            store.resolve_token("user-a", "disc-1", None).await.as_deref(),
            Some("full-account-token")
        );
        assert_eq!(
            store.resolve_token("user-b", "disc-1", Some("machine-1")).await,
            None
        );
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
        // Managed home profile `103` (no username or email) is excluded (MED-4).
        assert_eq!(ids, vec!["101", "104"]);
        assert_eq!(parsed[1].username, "partner");
    }
}
