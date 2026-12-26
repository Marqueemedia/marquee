//! Server-side Plex PIN discovery store and resource ranking.
//!
//! Owns [`PlexDiscoveryStore`], [`create_discovery_pin`], [`poll_discovery_pin`], and
//! [`discover_owned_machine_id`]. Does *not* own Plex user directory listing (`plex::cloud::users`)
//! or DB persistence (`marquee-core::media_servers`).
//! Invariant: caches an authorized PIN's token if `fetch_raw_resources` fails transiently so
//! users can retry without restarting Plex OAuth, and ranks local HTTPS ahead of local HTTP.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use moka::future::Cache;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;

use crate::http::{HttpClientFactory, reject_cloud_metadata_url};

use super::client::PlexTvClient;
use super::types::{
    DiscoveredPlexConnection, DiscoveredPlexServer, PlexDiscoveryPinError,
    PlexDiscoveryPollResponse, PlexPinResponse,
};

#[derive(Clone)]
pub(super) struct PendingPlexPin {
    pub(super) user_id: String,
    pub(super) code: String,
    pub(super) client_identifier: String,
    pub(super) api_base_url: String,
    /// Cached once `poll_pin` succeeds so a transient `/api/v2/resources` error does not destroy
    /// the authorized PIN before discovery completes.
    pub(super) authorized_token: Option<SecretString>,
}

#[derive(Clone)]
pub(super) struct DiscoveredPlexSession {
    pub(super) user_id: String,
    pub(super) account_auth_token: SecretString,
    pub(super) client_identifier: String,
    pub(super) api_base_url: String,
    /// Map of `machine_id` -> server-specific `access_token` (or account token fallback).
    pub(super) server_tokens: HashMap<String, SecretString>,
    /// Map of `machine_id` -> discovered connection URIs (binds token resolution to discovered origins).
    pub(super) server_uris: HashMap<String, Vec<String>>,
}

/// Short-lived in-memory store for admin Plex PIN OAuth + server discovery.
/// Keeps Plex access tokens on the server side so the browser only handles opaque discovery tokens.
#[derive(Clone)]
pub struct PlexDiscoveryStore {
    pub(super) pins: Cache<i64, PendingPlexPin>,
    pub(super) sessions: Cache<String, DiscoveredPlexSession>,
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
                authorized_token: None,
            },
        )
        .await;

    Ok(PlexPinResponse {
        pin_id: pin.id,
        code: pin.code,
        auth_url: pin.auth_url,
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
        return Err(PlexDiscoveryPinError::UnknownOrExpired.into());
    };

    if pending.user_id != user_id {
        return Err(PlexDiscoveryPinError::WrongUser.into());
    }

    let plex = PlexTvClient::new(http.clone(), &pending.api_base_url, &pending.client_identifier);
    let auth_token_sec = if let Some(cached) = pending.authorized_token.clone() {
        cached
    } else {
        let Some(tok) = plex
            .poll_pin(pin_id, &pending.code)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
        else {
            return Ok(PlexDiscoveryPollResponse::Pending);
        };
        tok
    };

    // Atomically remove the PIN while fetching resources so concurrent polls cannot mint
    // duplicate sessions, then restore it with `authorized_token` if the resource fetch fails.
    if store.pins.remove(&pin_id).await.is_none() {
        return Err(PlexDiscoveryPinError::AlreadyConsumed.into());
    }

    let auth_token = auth_token_sec.expose_secret().to_string();
    let resources = match plex.fetch_raw_resources(&auth_token).await {
        Ok(r) => r,
        Err(err) => {
            let mut retry_pin = pending;
            retry_pin.authorized_token = Some(auth_token_sec);
            store.pins.insert(pin_id, retry_pin).await;
            return Err(err);
        }
    };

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
