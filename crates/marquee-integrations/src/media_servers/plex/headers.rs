//! Shared Plex.tv / PMS HTTP header, token validation, and avatar URL sanitization helpers.
//!
//! Owns [`DEFAULT_PLEX_TV_BASE_URL`], `apply_plex_headers`, `is_valid_header_token`, and
//! `sanitize_plex_thumb_url`. Does *not* own HTTP calls (`plex::cloud`, `plex::mod`,
//! `plex::watchlist`).
//! Invariant: tokens are sent strictly via `X-Plex-Token` header and rejected if non-visible ASCII.

pub const DEFAULT_PLEX_TV_BASE_URL: &str = "https://plex.tv";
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

/// Validates that a Plex/Silo API token contains only visible ASCII characters (`0x21..=0x7E`).
pub(crate) fn is_valid_header_token(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| (0x21..=0x7E).contains(&b))
}

/// Validates a Plex user avatar/thumb URL (`https://`, no control characters or embedded creds).
pub(crate) fn sanitize_plex_thumb_url(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none()
    {
        return None;
    }
    Some(parsed.to_string())
}
