//! Unit tests for artwork download SSRF policy, redirect bounds, magic-byte validation,
//! pixel-bomb rejection, and JPEG/PNG variant generation.

use super::*;
use image::{ImageBuffer, Luma, Rgb, Rgba};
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
    let img = ImageBuffer::from_fn(w, h, |x, y| Rgb([(x % 255) as u8, 64, (y % 255) as u8]));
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
fn rejects_svg_html_empty_and_luma8_pixel_bombs() {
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
    assert!(matches!(
        process_artwork_bytes(b"", ArtworkKind::Poster),
        Err(ArtworkFetchError::UnsupportedFormat(_))
    ));

    // Construct a 4200x4200 (17.64 MP > 16 MP MAX_IMAGE_PIXELS) Luma8 PNG header bomb.
    let bomb = ImageBuffer::from_pixel(4200, 4200, Luma([0u8]));
    let mut bomb_bytes = Vec::new();
    DynamicImage::ImageLuma8(bomb)
        .write_to(&mut Cursor::new(&mut bomb_bytes), ImageFormat::Png)
        .unwrap();
    let err = process_artwork_bytes(&bomb_bytes, ArtworkKind::Poster).unwrap_err();
    assert!(
        matches!(err, ArtworkFetchError::DecodeFailed(ref m) if m.contains("pixel count")),
        "expected pixel count rejection, got {err:?}"
    );
}

#[tokio::test]
async fn fetch_enforces_public_only_ssrf_and_handles_bounded_redirects() {
    let server = MockServer::start().await;
    let http = HttpClientFactory::new_default();
    let resilience = HttpResilience::new();
    let sem = Arc::new(Semaphore::new(2));
    let cancel = CancellationToken::new();

    // Production default PublicOnly blocks both metadata and loopback/private IPs.
    for blocked in [
        "http://169.254.169.254/latest/meta-data/",
        &format!("{}/ok.jpg", server.uri()),
        "http://10.0.0.1/internal.jpg",
        "http://192.168.1.50/cam.jpg",
    ] {
        let err = fetch_and_process_artwork(&http, &resilience, &sem, blocked, ArtworkKind::Poster)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ArtworkFetchError::SsrfBlocked(_)),
            "expected SsrfBlocked for {blocked}, got {err:?}"
        );
        assert!(err.is_permanent());
    }

    // Proxy fetch always enforces PublicOnly.
    let proxy_loopback = fetch_and_process_proxy_image(
        &http,
        &resilience,
        &sem,
        &format!("{}/ok.jpg", server.uri()),
        false,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(proxy_loopback, ArtworkFetchError::SsrfBlocked(_)));

    // Local test policy handles 404, 200, safe relative redirect, and blocks metadata redirect.
    Mock::given(method("GET"))
        .and(path("/missing.jpg"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let err_404 = fetch_and_process_artwork_with_policy(
        &http,
        &resilience,
        &sem,
        &format!("{}/missing.jpg", server.uri()),
        ArtworkKind::Poster,
        ArtworkFetchPolicy::AllowLoopbackForTests,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(err_404.is_permanent());

    Mock::given(method("GET"))
        .and(path("/ok.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(make_jpeg_bytes(600, 900)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redir.jpg"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/ok.jpg"))
        .mount(&server)
        .await;
    let ok = fetch_and_process_artwork_with_policy(
        &http,
        &resilience,
        &sem,
        &format!("{}/redir.jpg", server.uri()),
        ArtworkKind::Poster,
        ArtworkFetchPolicy::AllowLoopbackForTests,
        &cancel,
    )
    .await
    .unwrap();
    assert_eq!(ok.width, 600);
    assert_eq!(ok.variants.len(), 3);

    Mock::given(method("GET"))
        .and(path("/evil-redir.jpg"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "http://169.254.169.254/latest/meta-data/"),
        )
        .mount(&server)
        .await;
    let evil = fetch_and_process_artwork_with_policy(
        &http,
        &resilience,
        &sem,
        &format!("{}/evil-redir.jpg", server.uri()),
        ArtworkKind::Poster,
        ArtworkFetchPolicy::AllowLoopbackForTests,
        &cancel,
    )
    .await
    .unwrap_err();
    assert!(matches!(evil, ArtworkFetchError::SsrfBlocked(_)));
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
    assert_eq!(
        decoded_logo.get_pixel(0, 0)[3],
        0,
        "alpha transparency must be preserved"
    );
}

#[test]
fn dns_errors_classify_as_transient_and_oversized_dimensions_fail_before_decode() {
    // M8: transient DNS failure/timeout must not impose 7-day permanent backoff.
    let dns_fail = classify_url_validation_err(anyhow::anyhow!("Failed to resolve target hostname"));
    assert!(matches!(dns_fail, ArtworkFetchError::TransientHttp(_)));
    assert!(!dns_fail.is_permanent());
    let dns_timeout =
        classify_url_validation_err(anyhow::anyhow!("Timed out resolving redirect hostname"));
    assert!(matches!(dns_timeout, ArtworkFetchError::TransientHttp(_)));
    assert!(!dns_timeout.is_permanent());
    let ssrf = classify_url_validation_err(anyhow::Error::new(
        crate::http::SsrfBlockedError("blocked".to_string()),
    ));
    assert!(matches!(ssrf, ArtworkFetchError::SsrfBlocked(_)));
    assert!(ssrf.is_permanent());

    // H1: oversized width/height fails with Limits attached before full decode.
    let big = make_png_bytes(8_193, 1);
    let err = process_artwork_bytes(&big, ArtworkKind::Poster)
        .expect_err("8193x1 must exceed MAX_IMAGE_DIMENSION");
    assert!(matches!(err, ArtworkFetchError::DecodeFailed(_)));
}
