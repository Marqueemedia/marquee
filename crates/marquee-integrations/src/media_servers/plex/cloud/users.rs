//! Plex.tv shared friend & Home user directory fetcher and XML parser.
//!
//! Owns [`fetch_server_users`], [`fetch_server_users_with_token`], and
//! `parse_plex_shared_users_xml`. Does *not* own PIN OAuth (`plex::cloud::discovery`) or Marquee
//! IAM provisioning (`marquee-core::external_auth`).
//! Invariant: surfaces `401`/`403`/`5xx` upstream failures, verifies `target_machine` ownership
//! before importing Plex Home users, and sanitizes `thumb` URLs (`https://`, no control chars).

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use secrecy::ExposeSecret;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, read_limited_text,
    validate_base_url,
};

use super::super::headers::{
    DEFAULT_PLEX_TV_BASE_URL, apply_plex_headers, is_valid_header_token, sanitize_plex_thumb_url,
};
use super::client::PlexTvClient;
use super::discovery::PlexDiscoveryStore;
use super::types::{DiscoveredPlexUser, PlexHomeUsersResponse, PlexUserProfile};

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
    if !is_valid_header_token(auth_token) {
        bail!("Plex token contains invalid characters");
    }

    let base = validate_base_url(api_base_url, DEFAULT_PLEX_TV_BASE_URL)?;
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

    if matches!(owner_res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        bail!("Plex token was rejected (HTTP {})", owner_res.status());
    }
    if owner_res.status().is_server_error() {
        bail!(
            "Plex account profile endpoint failed (HTTP {})",
            owner_res.status()
        );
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
                    thumb: sanitize_plex_thumb_url(owner.thumb.as_deref()),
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

    // Verify whether the token holder actually owns `target_machine` before trusting Home users.
    let owns_target_machine = match PlexTvClient::new(http.clone(), &base, client_identifier)
        .fetch_raw_resources(auth_token)
        .await
    {
        Ok(resources) => resources.iter().any(|r| {
            r.owned
                && r.client_identifier.trim().eq_ignore_ascii_case(target_machine)
                && r.provides
                    .split(',')
                    .any(|p| p.trim().eq_ignore_ascii_case("server"))
        }),
        Err(err) => {
            tracing::warn!(
                error = %err,
                "Failed verifying target Plex machine ownership; skipping Home user expansion"
            );
            false
        }
    };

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

    if matches!(shared_res.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        bail!("Plex shared users request rejected (HTTP {})", shared_res.status());
    }
    if shared_res.status().is_server_error() {
        bail!(
            "Plex shared users endpoint failed (HTTP {})",
            shared_res.status()
        );
    }

    if shared_res.status().is_success() {
        let xml = match read_limited_text(shared_res, DEFAULT_MAX_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(err) => {
                tracing::warn!(error = %err, "Failed reading Plex shared users XML body");
                String::new()
            }
        };
        for shared in parse_plex_shared_users_xml(&xml, target_machine, owns_target_machine) {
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

    // 3. Fetch Plex Home / managed / family users via /api/v2/home/users (JSON) only when owned.
    if owns_target_machine {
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
            Ok(home_res)
                if matches!(
                    home_res.status(),
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                ) =>
            {
                tracing::warn!(
                    status = %home_res.status(),
                    "Plex /api/v2/home/users rejected credentials; skipping Home users"
                );
            }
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
                                thumb: sanitize_plex_thumb_url(hu.thumb.as_deref()),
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
    }

    users.sort_by(|a, b| {
        b.is_owner
            .cmp(&a.is_owner)
            .then_with(|| a.username.to_ascii_lowercase().cmp(&b.username.to_ascii_lowercase()))
    });

    Ok(users)
}

pub(super) fn parse_plex_shared_users_xml(
    xml: &str,
    target_machine_id: &str,
    owns_target_machine: bool,
) -> Vec<DiscoveredPlexUser> {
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
                        let raw_thumb = read_attr(e, "thumb");
                        current = Some(PendingUser {
                            plex_id: id,
                            username,
                            email,
                            thumb: sanitize_plex_thumb_url(raw_thumb.as_deref()),
                            has_target_server: is_home && owns_target_machine,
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
                        && owns_target_machine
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
                        let raw_thumb = read_attr(e, "thumb");
                        out.push(DiscoveredPlexUser {
                            plex_id: id,
                            username,
                            email,
                            thumb: sanitize_plex_thumb_url(raw_thumb.as_deref()),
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
