//! Stateless HMAC-signed, CDN-allowlisted `/MediaCoverProxy/{token}/{filename}` support.
//!
//! Owns compact CDN reference encoding/decoding (`image.tmdb.org`, `artworks.thetvdb.com`,
//! `static.tvmaze.com`), domain-separated HMAC-SHA256 token signing/verification (supporting
//! `MARQUEE_PREVIOUS_SECRET_KEY` rotation), and bounded in-memory proxied image caching.
//! Does *not* own disk artwork storage (`artwork::storage`) or HTTP route wiring (`marquee-server`).
//! Invariants: tokens are strictly lowercase hex so Arr v3 path lowercasing never breaks HMAC
//! verification; rejects non-allowlisted origins, traversal, query strings, and invalid filenames.

use std::sync::Arc;

use chrono::Utc;
use marquee_domain::is_valid_proxy_filename;
use marquee_integrations::fetch_and_process_proxy_image;

use crate::crypto::SecretKey;
use crate::error::CoreError;

use super::{ArtworkService, ServedArtwork};

const PROXY_HMAC_DOMAIN: &[u8] = b"marquee:mediacoverproxy:v1";
const PROXY_MAC_HEX_LEN: usize = 32;
const MAX_COMPACT_REF_BYTES: usize = 260;

const ALLOWLISTED_CDN_PREFIXES: &[(&str, &str)] = &[
    ("t:", "https://image.tmdb.org/t/p/"),
    ("v:", "https://artworks.thetvdb.com/"),
    ("m:", "https://static.tvmaze.com/"),
];

fn is_safe_cdn_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= 256
        && rel.is_ascii()
        && !rel.starts_with('/')
        && !rel.contains("..")
        && !rel.contains('\\')
        && !rel.contains("//")
        && !rel.contains('?')
        && !rel.contains('#')
        && !rel.contains('@')
        && !rel.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
}

/// Compacts an allowlisted HTTPS CDN URL into `{tag}{relative_path}` or returns `None`.
pub(super) fn encode_allowlisted_cdn_ref(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    for &(tag, prefix) in ALLOWLISTED_CDN_PREFIXES {
        if let Some(rel) = trimmed.strip_prefix(prefix) {
            if is_safe_cdn_rel_path(rel) {
                return Some(format!("{tag}{rel}"));
            }
            return None;
        }
    }
    None
}

/// Reconstructs a canonical allowlisted HTTPS CDN URL from `{tag}{relative_path}`.
pub(super) fn decode_allowlisted_cdn_ref(compact_ref: &str) -> Option<String> {
    if compact_ref.len() > MAX_COMPACT_REF_BYTES {
        return None;
    }
    for &(tag, prefix) in ALLOWLISTED_CDN_PREFIXES {
        if let Some(rel) = compact_ref.strip_prefix(tag) {
            if is_safe_cdn_rel_path(rel) {
                return Some(format!("{prefix}{rel}"));
            }
            return None;
        }
    }
    None
}

/// Signs an allowlisted remote CDN URL bound to `filename` (lowercased) using lowercase hex.
pub(super) fn sign_proxy_token(
    secret_key: &SecretKey,
    raw_url: &str,
    filename: &str,
) -> Option<String> {
    if !is_valid_proxy_filename(filename) {
        return None;
    }
    let compact_ref = encode_allowlisted_cdn_ref(raw_url)?;
    let mac_input = format!("{compact_ref}:{}", filename.to_ascii_lowercase());
    let full_hex = secret_key.derive_domain_hmac_hex(PROXY_HMAC_DOMAIN, mac_input.as_bytes());
    let mac_hex = &full_hex[..PROXY_MAC_HEX_LEN];
    Some(format!("{mac_hex}-{}", hex::encode(compact_ref.as_bytes())))
}

/// Verifies a lowercase-hex proxy token bound to `filename` and returns the canonical CDN URL.
pub(super) fn verify_proxy_token(
    secret_key: &SecretKey,
    token: &str,
    filename: &str,
) -> Option<String> {
    if !is_valid_proxy_filename(filename) {
        return None;
    }
    let (mac_hex, ref_hex) = token.split_once('-')?;
    if ref_hex.is_empty()
        || ref_hex.len() > MAX_COMPACT_REF_BYTES * 2
        || !ref_hex.len().is_multiple_of(2)
        || !ref_hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let decoded_bytes = hex::decode(ref_hex).ok()?;
    let compact_ref = std::str::from_utf8(&decoded_bytes).ok()?;
    let mac_input = format!("{compact_ref}:{}", filename.to_ascii_lowercase());
    if !secret_key.verify_domain_hmac_hex(
        PROXY_HMAC_DOMAIN,
        mac_input.as_bytes(),
        mac_hex,
        PROXY_MAC_HEX_LEN,
    ) {
        return None;
    }
    decode_allowlisted_cdn_ref(compact_ref)
}

impl ArtworkService {
    /// Returns a lowercase-hex HMAC token for `/MediaCoverProxy/{token}/{filename}` if `remote_url`
    /// matches a trusted HTTPS artwork CDN prefix and `filename` passes allowlist validation.
    pub fn sign_proxy_token(&self, remote_url: &str, filename: &str) -> Option<String> {
        sign_proxy_token(&self.inner.secret_key, remote_url, filename)
    }

    /// Verifies an HMAC-signed proxy token, serves from bounded in-memory cache on hit, or
    /// fetches/validates/re-encodes from the allowlisted upstream CDN on miss (zero DB/disk writes).
    pub async fn serve_proxy_artwork(
        &self,
        token: &str,
        filename: &str,
    ) -> Result<Option<ServedArtwork>, CoreError> {
        let Some(cdn_url) = verify_proxy_token(&self.inner.secret_key, token, filename) else {
            return Ok(None);
        };
        let prefer_png = filename.to_ascii_lowercase().ends_with(".png");
        let cache_key = format!("{cdn_url}:{}", if prefer_png { "png" } else { "jpg" });
        if let Some(cached) = self.inner.proxy_cache.get(&cache_key).await {
            return Ok(Some((*cached).clone()));
        }

        let res = match fetch_and_process_proxy_image(
            &self.inner.http_factory,
            &self.inner.http_resilience,
            &self.inner.decode_semaphore,
            &cdn_url,
            prefer_png,
        )
        .await
        {
            Ok(img) => img,
            Err(err) => {
                tracing::debug!(error = %err.redacted_message(), "MediaCoverProxy upstream fetch failed");
                return Ok(None);
            }
        };

        let rev = marquee_domain::short_revision_from_hash(&res.content_hash);
        let served = Arc::new(ServedArtwork {
            bytes: res.bytes,
            content_type: res.format.content_type(),
            etag: format!("\"{rev}-proxy\""),
            content_hash: rev,
            updated_at: Utc::now(),
        });
        self.inner
            .proxy_cache
            .insert(cache_key, served.clone())
            .await;
        Ok(Some((*served).clone()))
    }
}
