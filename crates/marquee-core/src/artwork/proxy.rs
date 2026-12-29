//! Stateless HMAC-signed, expiring, CDN-allowlisted `/MediaCoverProxy/{token}/{filename}` support.
//!
//! Owns compact CDN reference encoding/decoding (`image.tmdb.org`, `artworks.thetvdb.com`,
//! `static.tvmaze.com`), domain-separated v2 HMAC-SHA256 token signing/verification with coarse
//! 7-day expiry (supporting `MARQUEE_PREVIOUS_SECRET_KEY` rotation), rate-limited cache misses, and
//! single-flight byte-weighted in-memory caching.
//! Does *not* own disk artwork storage (`artwork::storage`) or HTTP route wiring (`marquee-server`).
//! Invariants: tokens are strictly lowercase hex so Arr v3 path lowercasing never breaks HMAC
//! verification; rejects expired tokens, non-allowlisted origins, `%` escapes, and invalid filenames.

use std::sync::Arc;

use chrono::Utc;
use marquee_domain::is_valid_proxy_filename;
use marquee_integrations::fetch_and_process_proxy_image;

use crate::crypto::SecretKey;
use crate::error::CoreError;

use super::{ArtworkService, ServedArtwork};

const PROXY_HMAC_DOMAIN_V2: &[u8] = b"marquee:mediacoverproxy:v2";
const PROXY_MAC_HEX_LEN: usize = 32;
const MAX_COMPACT_REF_BYTES: usize = 260;
const PROXY_TOKEN_TTL_SECS: i64 = 7 * 24 * 3600;
const PROXY_TOKEN_BUCKET_SECS: i64 = 3600;
const PROXY_MISS_LIMIT_PER_MIN: u32 = 120;

const ALLOWLISTED_CDN_PREFIXES: &[(&str, &str)] = &[
    ("t:", "https://image.tmdb.org/t/p/"),
    ("v:", "https://artworks.thetvdb.com/"),
    ("m:", "https://static.tvmaze.com/"),
];

fn is_safe_cdn_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && rel.len() <= 256
        && !rel.starts_with('/')
        && !rel.contains("..")
        && !rel.contains("//")
        && rel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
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

fn token_expiry_at(now_secs: i64) -> i64 {
    let bucket = (now_secs / PROXY_TOKEN_BUCKET_SECS) * PROXY_TOKEN_BUCKET_SECS;
    bucket.saturating_add(PROXY_TOKEN_TTL_SECS)
}

/// Signs an allowlisted remote CDN URL bound to `filename` and a 7-day expiry timestamp using
/// lowercase hex (`{mac_hex}-{exp_hex}-{ref_hex}`).
pub(super) fn sign_proxy_token(
    secret_key: &SecretKey,
    raw_url: &str,
    filename: &str,
) -> Option<String> {
    sign_proxy_token_with_exp(
        secret_key,
        raw_url,
        filename,
        token_expiry_at(Utc::now().timestamp()),
    )
}

pub(super) fn sign_proxy_token_with_exp(
    secret_key: &SecretKey,
    raw_url: &str,
    filename: &str,
    exp_unix_secs: i64,
) -> Option<String> {
    if !is_valid_proxy_filename(filename) || exp_unix_secs <= 0 {
        return None;
    }
    let compact_ref = encode_allowlisted_cdn_ref(raw_url)?;
    let exp_hex = format!("{exp_unix_secs:x}");
    let mac_input = format!(
        "{exp_hex}:{compact_ref}:{}",
        filename.to_ascii_lowercase()
    );
    let full_hex = secret_key.derive_domain_hmac_hex(PROXY_HMAC_DOMAIN_V2, mac_input.as_bytes());
    let mac_hex = &full_hex[..PROXY_MAC_HEX_LEN];
    Some(format!(
        "{mac_hex}-{exp_hex}-{}",
        hex::encode(compact_ref.as_bytes())
    ))
}

/// Verifies a v2 lowercase-hex expiring proxy token bound to `filename` and returns the canonical
/// CDN URL. Rejects malformed, tampered, or expired tokens.
pub(super) fn verify_proxy_token(
    secret_key: &SecretKey,
    token: &str,
    filename: &str,
) -> Option<String> {
    verify_proxy_token_at(secret_key, token, filename, Utc::now().timestamp())
}

pub(super) fn verify_proxy_token_at(
    secret_key: &SecretKey,
    token: &str,
    filename: &str,
    now_unix_secs: i64,
) -> Option<String> {
    if !is_valid_proxy_filename(filename) {
        return None;
    }
    let mut parts = token.splitn(3, '-');
    let mac_hex = parts.next()?;
    let exp_hex = parts.next()?;
    let ref_hex = parts.next()?;
    if exp_hex.is_empty()
        || exp_hex.len() > 16
        || !exp_hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let exp_unix_secs = i64::from_str_radix(exp_hex, 16).ok()?;
    if exp_unix_secs <= now_unix_secs {
        return None;
    }
    if ref_hex.is_empty()
        || ref_hex.len() > MAX_COMPACT_REF_BYTES * 2
        || !ref_hex.len().is_multiple_of(2)
        || !ref_hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let decoded_bytes = hex::decode(ref_hex).ok()?;
    let compact_ref = std::str::from_utf8(&decoded_bytes).ok()?;
    let mac_input = format!(
        "{}:{compact_ref}:{}",
        exp_hex.to_ascii_lowercase(),
        filename.to_ascii_lowercase()
    );
    if !secret_key.verify_domain_hmac_hex(
        PROXY_HMAC_DOMAIN_V2,
        mac_input.as_bytes(),
        mac_hex,
        PROXY_MAC_HEX_LEN,
    ) {
        return None;
    }
    decode_allowlisted_cdn_ref(compact_ref)
}

impl ArtworkService {
    /// Returns a lowercase-hex expiring HMAC token for `/MediaCoverProxy/{token}/{filename}` if
    /// `remote_url` matches a trusted HTTPS artwork CDN prefix and `filename` passes allowlisting.
    pub fn sign_proxy_token(&self, remote_url: &str, filename: &str) -> Option<String> {
        sign_proxy_token(&self.inner.secret_key, remote_url, filename)
    }

    /// Verifies an expiring HMAC-signed proxy token, enforces `artwork_cache_enabled`, serves from
    /// byte-weighted in-memory cache on hit, or rate-limits and single-flight fetches on miss
    /// (zero DB/disk writes).
    pub async fn serve_proxy_artwork(
        &self,
        token: &str,
        filename: &str,
        actor_key: &str,
    ) -> Result<Option<ServedArtwork>, CoreError> {
        let Some(cdn_url) = verify_proxy_token(&self.inner.secret_key, token, filename) else {
            return Ok(None);
        };
        if !self.is_cache_enabled().await {
            return Ok(None);
        }
        let prefer_png = filename.to_ascii_lowercase().ends_with(".png");
        let cache_key = format!("{cdn_url}:{}", if prefer_png { "png" } else { "jpg" });
        if let Some(cached) = self.inner.proxy_cache.get(&cache_key).await {
            return Ok(Some((*cached).clone()));
        }

        // Charge per-actor rate limit only on cache misses.
        let actor_bucket = if actor_key.trim().is_empty() {
            "anon"
        } else {
            actor_key.trim()
        };
        self.inner
            .http_resilience
            .check_rate_limit(&format!("artwork:proxy:{actor_bucket}"), PROXY_MISS_LIMIT_PER_MIN)
            .await
            .map_err(|_| {
                CoreError::TooManyRequests(
                    "Too many uncached artwork proxy requests; please try again shortly".to_string(),
                )
            })?;

        let http_factory = self.inner.http_factory.clone();
        let http_resilience = self.inner.http_resilience.clone();
        let decode_semaphore = self.inner.decode_semaphore.clone();
        let cancel = self
            .inner
            .shutdown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .child_token();
        let fetched = self
            .inner
            .proxy_cache
            .try_get_with(cache_key, async move {
                let res = fetch_and_process_proxy_image(
                    &http_factory,
                    &http_resilience,
                    &decode_semaphore,
                    &cdn_url,
                    prefer_png,
                    &cancel,
                )
                .await?;
                let rev = marquee_domain::short_revision_from_hash(&res.content_hash);
                Ok::<Arc<ServedArtwork>, marquee_integrations::ArtworkFetchError>(Arc::new(
                    ServedArtwork {
                        bytes: res.bytes,
                        content_type: res.format.content_type(),
                        etag: format!("\"{rev}-proxy\""),
                        content_hash: rev,
                        updated_at: Utc::now(),
                    },
                ))
            })
            .await;

        match fetched {
            Ok(served) => Ok(Some((*served).clone())),
            Err(err) => {
                tracing::debug!(
                    error = %err.redacted_message(),
                    "MediaCoverProxy upstream fetch failed"
                );
                Ok(None)
            }
        }
    }
}
