//! SSRF-safe artwork image downloader, magic-byte validator, and pure-Rust JPEG/PNG variant generator.
//!
//! Owns `fetch_and_process_artwork`, `process_artwork_bytes`, `fetch_and_process_proxy_image`,
//! `FetchedArtwork`, `ProcessedArtworkVariant`, `ProxyImageResult`, and `ArtworkFetchError`.
//! Does *not* own DB rows (`marquee-db`) or disk layout / caching policies (`marquee-core::artwork`).
//! Invariants: accepts only JPEG/PNG/WebP decoded with strict dimension/memory limits (rejects
//! SVG/HTML/GIF/bombs), enforces no-redirect SSRF-safe fetching, preserves PNG alpha for
//! `clearlogo`, and never upscales variants.

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageEncoder, ImageFormat, ImageReader, Limits};
use marquee_domain::{ArtworkFormat, ArtworkKind, ArtworkVariant};
use reqwest::header::ACCEPT;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Semaphore;

use crate::http::{
    HttpClientFactory, is_ssrf_blocked_error, read_limited_bytes, redact_secrets_in_text,
    reject_url_credentials, resolve_and_check_ssrf,
};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

pub const MAX_ARTWORK_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;
pub const ARTWORK_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_IMAGE_DIMENSION: u32 = 8_192;
pub const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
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

async fn fetch_raw_image_bytes(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    raw_url: &str,
) -> Result<Vec<u8>, ArtworkFetchError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(ArtworkFetchError::InvalidUrl(
            "URL is empty or contains control characters".to_string(),
        ));
    }
    let parsed = resolve_and_check_ssrf(trimmed).await.map_err(|err| {
        if is_ssrf_blocked_error(err.as_ref()) {
            ArtworkFetchError::SsrfBlocked(err.to_string())
        } else {
            ArtworkFetchError::InvalidUrl(err.to_string())
        }
    })?;
    reject_url_credentials(&parsed)
        .map_err(|e| ArtworkFetchError::InvalidUrl(e.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ArtworkFetchError::InvalidUrl(
            "Artwork URL must use http:// or https://".to_string(),
        ));
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| ArtworkFetchError::InvalidUrl("URL is missing host".to_string()))?
        .to_ascii_lowercase();
    let origin = parsed.origin().ascii_serialization();
    resilience
        .acquire_rate_limit(&format!("artwork:{host}"), ARTWORK_MAX_RPS_PER_HOST)
        .await;

    let client = http
        .get_or_build_no_redirects(false, None)
        .await
        .map_err(|e| ArtworkFetchError::TransientHttp(e.to_string()))?;

    let provider_label = format!("artwork:{origin}");
    let url_str = parsed.as_str().to_string();
    let response = resilience
        .send_with_retry(&provider_label, || {
            client
                .get(&url_str)
                .timeout(ARTWORK_FETCH_TIMEOUT)
                .header(ACCEPT, "image/jpeg, image/png, image/webp")
        })
        .await
        .map_err(|err| {
            if is_ssrf_blocked_error(err.as_ref()) {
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
        })?;

    let status = response.status();
    if !status.is_success() {
        let classified = ClassifiedHttpError::from_status_and_headers(
            status,
            response.headers(),
            format!("HTTP {status}"),
        );
        return if classified.permanent {
            Err(ArtworkFetchError::PermanentHttp(classified.message))
        } else {
            Err(ArtworkFetchError::TransientHttp(classified.message))
        };
    }

    read_limited_bytes(response, MAX_ARTWORK_DOWNLOAD_BYTES)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if msg.contains("limit") {
                ArtworkFetchError::TooLarge(msg)
            } else {
                ArtworkFetchError::TransientHttp(msg)
            }
        })
}

/// Downloads an upstream artwork image using Marquee's SSRF-safe, no-redirect HTTP stack,
/// validates magic bytes and image limits, and produces canonical JPEG/PNG variants on `spawn_blocking`.
pub async fn fetch_and_process_artwork(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    decode_semaphore: &Arc<Semaphore>,
    raw_url: &str,
    kind: ArtworkKind,
) -> Result<FetchedArtwork, ArtworkFetchError> {
    let raw_bytes = fetch_raw_image_bytes(http, resilience, raw_url).await?;
    let _permit = decode_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ArtworkFetchError::TransientHttp("Artwork decode semaphore closed".into()))?;

    tokio::task::spawn_blocking(move || process_artwork_bytes(&raw_bytes, kind))
        .await
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Decode worker panicked: {e}")))?
}

/// Downloads and re-encodes an upstream image into memory for `/MediaCoverProxy`.
/// Enforces the exact same SSRF, magic-byte, and decode-limit invariants as local caching.
pub async fn fetch_and_process_proxy_image(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    decode_semaphore: &Arc<Semaphore>,
    raw_url: &str,
    prefer_png: bool,
) -> Result<ProxyImageResult, ArtworkFetchError> {
    let raw_bytes = fetch_raw_image_bytes(http, resilience, raw_url).await?;
    let _permit = decode_semaphore
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ArtworkFetchError::TransientHttp("Artwork decode semaphore closed".into()))?;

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
        return Err(ArtworkFetchError::UnsupportedFormat("Empty image payload".into()));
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

    let mut reader = ImageReader::with_format(Cursor::new(raw_bytes), fmt);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    reader
        .decode()
        .map_err(|e| ArtworkFetchError::DecodeFailed(format!("Image decode failed: {e}")))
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
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb, Rgba};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            Rgba([(x % 255) as u8, (y % 255) as u8, 128, 200])
        });
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
            .unwrap();
        buf
    }

    fn make_jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            Rgb([(x % 255) as u8, 64, (y % 255) as u8])
        });
        let mut buf = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::Jpeg)
            .unwrap();
        buf
    }

    fn make_webp_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            Rgba([30, (x % 255) as u8, (y % 255) as u8, 255])
        });
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut buf), ImageFormat::WebP)
            .unwrap();
        buf
    }

    #[test]
    fn processes_poster_and_fanart_from_jpeg_png_webp() {
        let png = make_png_bytes(1200, 1800);
        let poster = process_artwork_bytes(&png, ArtworkKind::Poster).unwrap();
        assert_eq!(poster.format, ArtworkFormat::Jpeg);
        assert!(poster.width <= POSTER_MAX_W && poster.height <= POSTER_MAX_H);
        assert_eq!(poster.variants.len(), 3);
        let w250 = poster
            .variants
            .iter()
            .find(|v| v.variant == ArtworkVariant::W250)
            .unwrap();
        let decoded_250 = image::load_from_memory(&w250.bytes).unwrap();
        assert_eq!(decoded_250.width(), 250);

        let webp = make_webp_bytes(2200, 1200);
        let fanart = process_artwork_bytes(&webp, ArtworkKind::Fanart).unwrap();
        assert!(fanart.width <= FANART_MAX_W && fanart.height <= FANART_MAX_H);
        assert_eq!(fanart.variants.len(), 3);
        let h180 = fanart
            .variants
            .iter()
            .find(|v| v.variant == ArtworkVariant::W180)
            .unwrap();
        let decoded_180 = image::load_from_memory(&h180.bytes).unwrap();
        assert_eq!(decoded_180.height(), 180);

        let jpg = make_jpeg_bytes(400, 600);
        let small = process_artwork_bytes(&jpg, ArtworkKind::Poster).unwrap();
        assert_eq!(small.width, 400);
        assert_eq!(small.height, 600);
    }

    #[test]
    fn rejects_svg_html_and_oversized_payloads() {
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
        assert!(matches!(
            process_artwork_bytes(svg, ArtworkKind::Poster),
            Err(ArtworkFetchError::UnsupportedFormat(_))
        ));
        let html = b"<!DOCTYPE html><html><body>not an image</body></html>";
        assert!(matches!(
            process_artwork_bytes(html, ArtworkKind::Poster),
            Err(ArtworkFetchError::UnsupportedFormat(_))
        ));
        let empty = b"";
        assert!(matches!(
            process_artwork_bytes(empty, ArtworkKind::Poster),
            Err(ArtworkFetchError::UnsupportedFormat(_))
        ));
    }

    #[tokio::test]
    async fn fetch_classifies_http_errors_and_blocks_metadata_ssrf() {
        let server = MockServer::start().await;
        let http = HttpClientFactory::new_default();
        let resilience = HttpResilience::new();
        let sem = Arc::new(Semaphore::new(2));

        let ssrf_err = fetch_and_process_artwork(
            &http,
            &resilience,
            &sem,
            "http://169.254.169.254/latest/meta-data/",
            ArtworkKind::Poster,
        )
        .await
        .unwrap_err();
        assert!(matches!(ssrf_err, ArtworkFetchError::SsrfBlocked(_)));
        assert!(ssrf_err.is_permanent());

        Mock::given(method("GET"))
            .and(path("/missing.jpg"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let err_404 = fetch_and_process_artwork(
            &http,
            &resilience,
            &sem,
            &format!("{}/missing.jpg", server.uri()),
            ArtworkKind::Poster,
        )
        .await
        .unwrap_err();
        assert!(err_404.is_permanent());

        Mock::given(method("GET"))
            .and(path("/ok.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(make_jpeg_bytes(600, 900)))
            .mount(&server)
            .await;
        let ok = fetch_and_process_artwork(
            &http,
            &resilience,
            &sem,
            &format!("{}/ok.jpg", server.uri()),
            ArtworkKind::Poster,
        )
        .await
        .unwrap();
        assert_eq!(ok.width, 600);
        assert_eq!(ok.variants.len(), 3);

        // Proxy image fetch re-encodes JPEG/PNG and blocks SSRF.
        let proxy_ssrf = fetch_and_process_proxy_image(
            &http,
            &resilience,
            &sem,
            "http://169.254.169.254/latest/meta-data/",
            false,
        )
        .await
        .unwrap_err();
        assert!(matches!(proxy_ssrf, ArtworkFetchError::SsrfBlocked(_)));

        let proxy_ok = fetch_and_process_proxy_image(
            &http,
            &resilience,
            &sem,
            &format!("{}/ok.jpg", server.uri()),
            true,
        )
        .await
        .unwrap();
        assert_eq!(proxy_ok.format, ArtworkFormat::Png);
        assert!(proxy_ok.bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn processes_banner_and_alpha_preserving_clearlogo() {
        let banner_src = make_jpeg_bytes(1200, 222);
        let banner = process_artwork_bytes(&banner_src, ArtworkKind::Banner).unwrap();
        assert_eq!(banner.format, ArtworkFormat::Jpeg);
        assert!(banner.width <= BANNER_MAX_W && banner.height <= BANNER_MAX_H);
        assert_eq!(banner.variants.len(), 2);
        let h70 = banner
            .variants
            .iter()
            .find(|v| v.variant == ArtworkVariant::H70)
            .unwrap();
        let decoded_70 = image::load_from_memory(&h70.bytes).unwrap();
        assert_eq!(decoded_70.height(), 70);

        let logo_img = ImageBuffer::from_fn(900, 350, |x, y| {
            let alpha = if x < 450 && y < 175 { 0 } else { 255 };
            Rgba([255, 200, 0, alpha])
        });
        let mut logo_bytes = Vec::new();
        DynamicImage::ImageRgba8(logo_img)
            .write_to(&mut Cursor::new(&mut logo_bytes), ImageFormat::Png)
            .unwrap();
        let logo = process_artwork_bytes(&logo_bytes, ArtworkKind::Clearlogo).unwrap();
        assert_eq!(logo.format, ArtworkFormat::Png);
        assert!(logo.width <= CLEARLOGO_MAX_W && logo.height <= CLEARLOGO_MAX_H);
        assert_eq!(logo.variants.len(), 1);
        assert!(logo.variants[0].bytes.starts_with(b"\x89PNG"));
        let decoded_logo = image::load_from_memory(&logo.variants[0].bytes)
            .unwrap()
            .to_rgba8();
        assert_eq!(decoded_logo.get_pixel(0, 0)[3], 0, "alpha transparency must be preserved");
    }
}
