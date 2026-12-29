//! SSRF-safe artwork image downloader, magic-byte validator, and pure-Rust JPEG/PNG variant generator.
//!
//! Owns `fetch_and_process_artwork`, `fetch_and_process_artwork_with_policy`, `process_artwork_bytes`,
//! `fetch_and_process_proxy_image`, `ArtworkFetchPolicy`, `FetchedArtwork`, `ProcessedArtworkVariant`,
//! `ProxyImageResult`, and `ArtworkFetchError`.
//! Does *not* own DB rows (`marquee-db`) or disk layout / caching policies (`marquee-core::artwork`).
//! Invariants: accepts only JPEG/PNG/WebP decoded with strict dimension/pixel/memory limits
//! (rejects SVG/HTML/GIF/decompression bombs), enforces `PublicOnly` DNS pinning and bounded manual
//! redirect validation in production, honors `CancellationToken`, preserves PNG alpha for `clearlogo`,
//! and never upscales variants.

use std::convert::Infallible;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};
use marquee_domain::{ArtworkFormat, ArtworkKind, ArtworkVariant};
use reqwest::header::{ACCEPT, LOCATION};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http::{
    HttpClientFactory, is_ssrf_blocked_error, read_limited_bytes, redact_secrets_in_text,
    reject_url_credentials, resolve_and_check_ssrf, validate_public_backchannel_url,
    validate_redirect_target,
};
use crate::resilience::{ClassifiedHttpError, GatedRetryError, HttpResilience};

pub const MAX_ARTWORK_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;
pub const ARTWORK_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_IMAGE_DIMENSION: u32 = 8_192;
/// Maximum decoded pixel count (16 MP), ensuring `to_rgba8()` never exceeds 64 MiB even for `Luma8`.
pub const MAX_IMAGE_PIXELS: u64 = 16_777_216;
pub const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_ARTWORK_REDIRECTS: usize = 3;
pub const JPEG_QUALITY: u8 = 85;
pub const POSTER_MAX_W: u32 = 1_000;
pub const POSTER_MAX_H: u32 = 1_500;
pub const FANART_MAX_W: u32 = 1_920;
pub const FANART_MAX_H: u32 = 1_080;
pub const BANNER_MAX_W: u32 = 1_000;
pub const BANNER_MAX_H: u32 = 185;
pub const CLEARLOGO_MAX_W: u32 = 800;
pub const CLEARLOGO_MAX_H: u32 = 310;

const ARTWORK_MAX_RPS_PER_HOST: u32 = 10;

/// SSRF origin policy for artwork downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArtworkFetchPolicy {
    /// Production default: blocks loopback, RFC1918, ULA, CGNAT, single-label, and metadata IPs
    /// and pins DNS via `PublicOnlyDnsResolver`.
    #[default]
    PublicOnly,
    /// Opt-in policy exclusively for local `wiremock` integration tests (still blocks cloud metadata).
    AllowLoopbackForTests,
}

/// Single encoded artwork variant (JPEG or PNG) ready to write atomically under `media_cover/`.
#[derive(Debug, Clone)]
pub struct ProcessedArtworkVariant {
    pub variant: ArtworkVariant,
    pub bytes: Vec<u8>,
}

/// Re-encoded in-memory image returned by [`fetch_and_process_proxy_image`] for `/MediaCoverProxy`.
#[derive(Debug, Clone)]
pub struct ProxyImageResult {
    pub bytes: Vec<u8>,
    pub format: ArtworkFormat,
    pub content_hash: String,
}

/// Decoded, validated, and resized artwork payload returned by [`fetch_and_process_artwork`].
#[derive(Debug, Clone)]
pub struct FetchedArtwork {
    pub format: ArtworkFormat,
    pub width: u32,
    pub height: u32,
    pub content_hash: String,
    pub total_bytes: u64,
    pub variants_mask: i32,
    pub variants: Vec<ProcessedArtworkVariant>,
}

/// Typed fetch/validation failure classifying permanent vs. transient retry eligibility.
#[derive(Debug, Error)]
pub enum ArtworkFetchError {
    #[error("Invalid artwork URL: {0}")]
    InvalidUrl(String),
    #[error("Artwork URL blocked by SSRF policy: {0}")]
    SsrfBlocked(String),
    #[error("Upstream returned permanent HTTP error: {0}")]
    PermanentHttp(String),
    #[error("Upstream returned transient error: {0}")]
    TransientHttp(String),
    #[error("Artwork fetch cancelled")]
    Cancelled,
    #[error("Artwork download exceeded {MAX_ARTWORK_DOWNLOAD_BYTES} byte limit: {0}")]
    TooLarge(String),
    #[error("Unsupported artwork image format: {0}")]
    UnsupportedFormat(String),
    #[error("Artwork decode/encode failed: {0}")]
    DecodeFailed(String),
}

impl ArtworkFetchError {
    /// Returns `true` when retrying soon is futile (4xx, SSRF block, invalid URL, unsupported format).
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::InvalidUrl(_)
                | Self::SsrfBlocked(_)
                | Self::PermanentHttp(_)
                | Self::TooLarge(_)
                | Self::UnsupportedFormat(_)
                | Self::DecodeFailed(_)
        )
    }

    /// Returns a secret-redacted, bounded diagnostic message suitable for `media_artwork.last_error`.
    pub fn redacted_message(&self) -> String {
        redact_secrets_in_text(&self.to_string())
            .chars()
            .take(512)
            .collect()
    }
}

fn classify_url_validation_err(err: anyhow::Error) -> ArtworkFetchError {
    if is_ssrf_blocked_error(err.as_ref()) {
        ArtworkFetchError::SsrfBlocked(err.to_string())
    } else {
        let msg = err.to_string();
        if msg.contains("Failed to resolve") || msg.contains("Timed out resolving") {
            ArtworkFetchError::TransientHttp(msg)
        } else {
            ArtworkFetchError::InvalidUrl(msg)
        }
    }
}

async fn validate_artwork_url(
    raw_url: &str,
    policy: ArtworkFetchPolicy,
) -> Result<Url, ArtworkFetchError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(ArtworkFetchError::InvalidUrl(
            "URL is empty or contains control characters".to_string(),
        ));
    }
    let parsed = match policy {
        ArtworkFetchPolicy::PublicOnly => {
            let url = Url::parse(trimmed)
                .map_err(|e| ArtworkFetchError::InvalidUrl(e.to_string()))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ArtworkFetchError::InvalidUrl(
                    "Artwork URL must use http:// or https://".to_string(),
                ));
            }
            reject_url_credentials(&url)
                .map_err(|e| ArtworkFetchError::InvalidUrl(e.to_string()))?;
            validate_public_backchannel_url(&url)
                .await
                .map_err(classify_url_validation_err)?;
            url
        }
        ArtworkFetchPolicy::AllowLoopbackForTests => {
            let url = resolve_and_check_ssrf(trimmed)
                .await
                .map_err(classify_url_validation_err)?;
            reject_url_credentials(&url)
                .map_err(|e| ArtworkFetchError::InvalidUrl(e.to_string()))?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(ArtworkFetchError::InvalidUrl(
                    "Artwork URL must use http:// or https://".to_string(),
                ));
            }
            url
        }
    };
    Ok(parsed)
}

async fn fetch_raw_image_bytes(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    raw_url: &str,
    policy: ArtworkFetchPolicy,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, ArtworkFetchError> {
    if cancel.is_cancelled() {
        return Err(ArtworkFetchError::Cancelled);
    }

    let mut current_url = tokio::select! {
        _ = cancel.cancelled() => return Err(ArtworkFetchError::Cancelled),
        res = validate_artwork_url(raw_url, policy) => res?,
    };
    let client = match policy {
        ArtworkFetchPolicy::PublicOnly => http.get_or_build_public_only_no_redirects(false, None).await,
        ArtworkFetchPolicy::AllowLoopbackForTests => http.get_or_build_no_redirects(false, None).await,
    }
    .map_err(|e| ArtworkFetchError::TransientHttp(e.to_string()))?;

    let mut redirects = 0usize;
    let response = loop {
        if cancel.is_cancelled() {
            return Err(ArtworkFetchError::Cancelled);
        }
        let host = current_url
            .host_str()
            .ok_or_else(|| ArtworkFetchError::InvalidUrl("URL is missing host".to_string()))?
            .to_ascii_lowercase();
        let origin = current_url.origin().ascii_serialization();
        if !resilience
            .acquire_rate_limit_cancellable(
                &format!("artwork:{host}"),
                ARTWORK_MAX_RPS_PER_HOST,
                Some(cancel),
            )
            .await
        {
            return Err(ArtworkFetchError::Cancelled);
        }

        let provider_label = format!("artwork:{origin}");
        let url_str = current_url.as_str().to_string();
        let resp = resilience
            .send_with_retry_gated_cancellable(
                &provider_label,
                || async { Ok::<(), Infallible>(()) },
                || {
                    client
                        .get(&url_str)
                        .timeout(ARTWORK_FETCH_TIMEOUT)
                        .header(ACCEPT, "image/jpeg, image/png, image/webp")
                },
                Some(cancel),
            )
            .await
            .map_err(|err| match err {
                GatedRetryError::Gate(never) => match never {},
                GatedRetryError::Http(err) => {
                    if cancel.is_cancelled() {
                        ArtworkFetchError::Cancelled
                    } else if is_ssrf_blocked_error(err.as_ref()) {
                        ArtworkFetchError::SsrfBlocked(err.to_string())
                    } else if let Some(http_err) = err.downcast_ref::<ClassifiedHttpError>() {
                        if http_err.permanent {
                            ArtworkFetchError::PermanentHttp(http_err.message.clone())
                        } else {
                            ArtworkFetchError::TransientHttp(http_err.message.clone())
                        }
                    } else {
                        ArtworkFetchError::TransientHttp(err.to_string())
                    }
                }
            })?;

        let status = resp.status();
        if status.is_redirection() {
            if redirects >= MAX_ARTWORK_REDIRECTS {
                return Err(ArtworkFetchError::PermanentHttp(format!(
                    "Too many redirects (>{MAX_ARTWORK_REDIRECTS})"
                )));
            }
            let Some(location) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(ArtworkFetchError::PermanentHttp(format!(
                    "HTTP {status} redirect missing Location header"
                )));
            };
            let started_public = matches!(policy, ArtworkFetchPolicy::PublicOnly);
            let next_url = tokio::select! {
                _ = cancel.cancelled() => return Err(ArtworkFetchError::Cancelled),
                res = validate_redirect_target(&current_url, location, started_public) => {
                    res.map_err(classify_url_validation_err)?
                }
            };
            redirects += 1;
            current_url = next_url;
            continue;
        }
        if !status.is_success() {
            let classified = ClassifiedHttpError::from_status_and_headers(
                status,
                resp.headers(),
                format!("HTTP {status}"),
            );
            return if classified.permanent {
                Err(ArtworkFetchError::PermanentHttp(classified.message))
            } else {
                Err(ArtworkFetchError::TransientHttp(classified.message))
            };
        }
        break resp;
    };

    tokio::select! {
        _ = cancel.cancelled() => Err(ArtworkFetchError::Cancelled),
        res = read_limited_bytes(response, MAX_ARTWORK_DOWNLOAD_BYTES) => {
            res.map_err(|e| {
                let msg = e.to_string();
                if msg.contains("limit") {
                    ArtworkFetchError::TooLarge(msg)
                } else {
                    ArtworkFetchError::TransientHttp(msg)
                }
            })
        }
    }
}

/// Downloads an upstream artwork image using `PublicOnly` SSRF protection, validates magic bytes
/// and pixel/memory limits, and produces canonical JPEG/PNG variants on `spawn_blocking`.
pub async fn fetch_and_process_artwork(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    decode_semaphore: &Arc<Semaphore>,
    raw_url: &str,
    kind: ArtworkKind,
) -> Result<FetchedArtwork, ArtworkFetchError> {
    let cancel = CancellationToken::new();
    fetch_and_process_artwork_with_policy(
        http,
        resilience,
        decode_semaphore,
        raw_url,
        kind,
        ArtworkFetchPolicy::PublicOnly,
        &cancel,
    )
    .await
}

/// Same as [`fetch_and_process_artwork`] with an explicit [`ArtworkFetchPolicy`] and
/// [`CancellationToken`].
pub async fn fetch_and_process_artwork_with_policy(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    decode_semaphore: &Arc<Semaphore>,
    raw_url: &str,
    kind: ArtworkKind,
    policy: ArtworkFetchPolicy,
    cancel: &CancellationToken,
) -> Result<FetchedArtwork, ArtworkFetchError> {
    let raw_bytes = fetch_raw_image_bytes(http, resilience, raw_url, policy, cancel).await?;
    let _permit = tokio::select! {
        _ = cancel.cancelled() => return Err(ArtworkFetchError::Cancelled),
        res = decode_semaphore.clone().acquire_owned() => {
            res.map_err(|_| ArtworkFetchError::TransientHttp("Artwork decode semaphore closed".into()))?
        }
    };

    tokio::task::spawn_blocking(move || process_artwork_bytes(&raw_bytes, kind))
        .await
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Decode worker panicked: {e}")))?
}

/// Downloads and re-encodes an upstream image into memory for `/MediaCoverProxy`.
/// Always enforces `ArtworkFetchPolicy::PublicOnly`, magic-byte validation, and pixel/decode limits.
pub async fn fetch_and_process_proxy_image(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    decode_semaphore: &Arc<Semaphore>,
    raw_url: &str,
    prefer_png: bool,
    cancel: &CancellationToken,
) -> Result<ProxyImageResult, ArtworkFetchError> {
    let raw_bytes = fetch_raw_image_bytes(
        http,
        resilience,
        raw_url,
        ArtworkFetchPolicy::PublicOnly,
        cancel,
    )
    .await?;
    let _permit = tokio::select! {
        _ = cancel.cancelled() => return Err(ArtworkFetchError::Cancelled),
        res = decode_semaphore.clone().acquire_owned() => {
            res.map_err(|_| ArtworkFetchError::TransientHttp("Artwork decode semaphore closed".into()))?
        }
    };

    tokio::task::spawn_blocking(move || process_proxy_image_bytes(&raw_bytes, prefer_png))
        .await
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Decode worker panicked: {e}")))?
}

fn encode_jpeg(img: &DynamicImage) -> Result<Vec<u8>, ArtworkFetchError> {
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
    encoder
        .encode_image(&rgb)
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("JPEG encode failed: {e}")))?;
    Ok(out)
}

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, ArtworkFetchError> {
    let rgba = img.to_rgba8();
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(
            rgba.as_raw(),
            rgba.width(),
            rgba.height(),
            ColorType::Rgba8.into(),
        )
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("PNG encode failed: {e}")))?;
    Ok(out)
}

fn decode_validated_image(raw_bytes: &[u8]) -> Result<DynamicImage, ArtworkFetchError> {
    if raw_bytes.is_empty() {
        return Err(ArtworkFetchError::UnsupportedFormat(
            "Empty image payload".into(),
        ));
    }
    if raw_bytes.len() > MAX_ARTWORK_DOWNLOAD_BYTES {
        return Err(ArtworkFetchError::TooLarge(format!(
            "{} bytes",
            raw_bytes.len()
        )));
    }

    let fmt = image::guess_format(raw_bytes).map_err(|_| {
        ArtworkFetchError::UnsupportedFormat("Unrecognized image magic bytes".to_string())
    })?;
    if !matches!(fmt, ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP) {
        return Err(ArtworkFetchError::UnsupportedFormat(format!(
            "Disallowed format {fmt:?} (allowed: JPEG, PNG, WebP)"
        )));
    }

    // Attach strict limits BEFORE creating the decoder so pre-IDAT ancillary chunks (such as
    // PNG `iCCP`) cannot allocate 512 MiB under `Limits::default()`, and decode in a single pass
    // (avoiding double-copying 15 MiB JPEGs).
    let mut reader = ImageReader::with_format(Cursor::new(raw_bytes), fmt);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let mut decoder = reader
        .into_decoder()
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Invalid image header: {e}")))?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
        return Err(ArtworkFetchError::DecodeFailed(format!(
            "Image dimensions {w}x{h} exceed limit ({MAX_IMAGE_DIMENSION}x{MAX_IMAGE_DIMENSION})"
        )));
    }
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if pixels > MAX_IMAGE_PIXELS {
        return Err(ArtworkFetchError::DecodeFailed(format!(
            "Image pixel count {pixels} exceeds limit ({MAX_IMAGE_PIXELS})"
        )));
    }
    if decoder.total_bytes() > MAX_DECODE_ALLOC_BYTES {
        return Err(ArtworkFetchError::DecodeFailed(format!(
            "Image decoded buffer size {} exceeds limit ({MAX_DECODE_ALLOC_BYTES})",
            decoder.total_bytes()
        )));
    }

    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder)
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Image decode failed: {e}")))?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

fn process_proxy_image_bytes(
    raw_bytes: &[u8],
    prefer_png: bool,
) -> Result<ProxyImageResult, ArtworkFetchError> {
    let decoded = decode_validated_image(raw_bytes)?;
    let (max_w, max_h) = if decoded.width() > decoded.height() {
        (FANART_MAX_W, FANART_MAX_H)
    } else {
        (POSTER_MAX_W, POSTER_MAX_H)
    };
    let bounded = if decoded.width() > max_w || decoded.height() > max_h {
        decoded.resize(max_w, max_h, FilterType::Lanczos3)
    } else {
        decoded
    };
    let (format, bytes) = if prefer_png {
        (ArtworkFormat::Png, encode_png(&bounded)?)
    } else {
        (ArtworkFormat::Jpeg, encode_jpeg(&bounded)?)
    };
    let content_hash = sha256_hex(&bytes);
    Ok(ProxyImageResult {
        bytes,
        format,
        content_hash,
    })
}

fn resize_to_fit_width(img: &DynamicImage, max_w: u32, filter: FilterType) -> DynamicImage {
    if img.width() <= max_w || max_w == 0 {
        return img.clone();
    }
    let scale = f64::from(max_w) / f64::from(img.width());
    let new_h = (f64::from(img.height()) * scale).round().max(1.0) as u32;
    img.resize_exact(max_w, new_h, filter)
}

fn resize_to_fit_height(img: &DynamicImage, max_h: u32, filter: FilterType) -> DynamicImage {
    if img.height() <= max_h || max_h == 0 {
        return img.clone();
    }
    let scale = f64::from(max_h) / f64::from(img.height());
    let new_w = (f64::from(img.width()) * scale).round().max(1.0) as u32;
    img.resize_exact(new_w, max_h, filter)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Validates magic bytes, enforces pixel/memory limits, and encodes canonical JPEG/PNG variants.
pub fn process_artwork_bytes(
    raw_bytes: &[u8],
    kind: ArtworkKind,
) -> Result<FetchedArtwork, ArtworkFetchError> {
    let decoded = decode_validated_image(raw_bytes)?;

    let (max_w, max_h) = match kind {
        ArtworkKind::Poster => (POSTER_MAX_W, POSTER_MAX_H),
        ArtworkKind::Fanart => (FANART_MAX_W, FANART_MAX_H),
        ArtworkKind::Banner => (BANNER_MAX_W, BANNER_MAX_H),
        ArtworkKind::Clearlogo => (CLEARLOGO_MAX_W, CLEARLOGO_MAX_H),
    };

    let full_img = if decoded.width() > max_w || decoded.height() > max_h {
        decoded.resize(max_w, max_h, FilterType::Lanczos3)
    } else {
        decoded
    };
    let width = full_img.width();
    let height = full_img.height();
    let out_format = kind.default_format();
    let full_bytes = match out_format {
        ArtworkFormat::Png => encode_png(&full_img)?,
        _ => encode_jpeg(&full_img)?,
    };
    let content_hash = sha256_hex(&full_bytes);

    let mut variants = Vec::new();
    let mut variants_mask = 0i32;
    let mut total_bytes = 0u64;

    let mut push_variant = |variant: ArtworkVariant, bytes: Vec<u8>| {
        variants_mask |= variant.bit_mask();
        total_bytes = total_bytes.saturating_add(bytes.len() as u64);
        variants.push(ProcessedArtworkVariant { variant, bytes });
    };

    push_variant(ArtworkVariant::Full, full_bytes.clone());

    match kind {
        ArtworkKind::Poster => {
            let b500 = if width > 500 {
                encode_jpeg(&resize_to_fit_width(&full_img, 500, FilterType::Triangle))?
            } else {
                full_bytes.clone()
            };
            let b250 = if width > 250 {
                encode_jpeg(&resize_to_fit_width(&full_img, 250, FilterType::Triangle))?
            } else {
                full_bytes
            };
            push_variant(ArtworkVariant::W500, b500);
            push_variant(ArtworkVariant::W250, b250);
        }
        ArtworkKind::Fanart => {
            let b360 = if height > 360 {
                encode_jpeg(&resize_to_fit_height(&full_img, 360, FilterType::Triangle))?
            } else {
                full_bytes.clone()
            };
            let b180 = if height > 180 {
                encode_jpeg(&resize_to_fit_height(&full_img, 180, FilterType::Triangle))?
            } else {
                full_bytes
            };
            push_variant(ArtworkVariant::W360, b360);
            push_variant(ArtworkVariant::W180, b180);
        }
        ArtworkKind::Banner => {
            let b70 = if height > 70 {
                encode_jpeg(&resize_to_fit_height(&full_img, 70, FilterType::Triangle))?
            } else {
                full_bytes
            };
            push_variant(ArtworkVariant::H70, b70);
        }
        ArtworkKind::Clearlogo => {}
    }

    Ok(FetchedArtwork {
        format: out_format,
        width,
        height,
        content_hash,
        total_bytes,
        variants_mask,
        variants,
    })
}

#[cfg(test)]
mod tests;
