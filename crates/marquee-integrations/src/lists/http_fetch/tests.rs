//! Unit tests for `lists::http_fetch` URL validation, SSRF, redirects, and secret scrubbing.

use super::*;


#[test]
fn validates_custom_auth_headers_and_rejects_injection_or_forbidden_names() {
    assert_eq!(
        validate_custom_auth_header_name("Authorization").unwrap(),
        "Authorization"
    );
    assert_eq!(
        validate_custom_auth_header_name("X-Api-Key").unwrap(),
        "X-Api-Key"
    );
    for bad in [
        "",
        "Host",
        "cookie",
        "Content-Length",
        "Transfer-Encoding",
        "X-Forwarded-For",
        "X-Forwarded-Custom",
        "User-Agent",
        "Accept",
        "Accept-Language",
        "Metadata-Flavor",
        "X-Aws-Ec2-Metadata-Token",
        "Bad\r\nHeader",
        "Authorization\r\n",
        "Has Space",
        "Colon:Name",
    ] {
        assert!(
            validate_custom_auth_header_name(bad).is_err(),
            "expected rejection for header name {bad:?}"
        );
    }
    assert!(validate_custom_auth_header_value("Bearer tok_123").is_ok());
    assert!(validate_custom_auth_header_value("bad\r\ninjected").is_err());
    assert!(validate_custom_auth_header_value("  tok\n").is_err());
    assert!(validate_custom_auth_header_value("   ").is_err());

    // Scheme-stripped and mixed-case upper/lowercase percent-encoded secret scrubbing
    let bearer = SecretString::from("Bearer My/Secret+Tok".to_string());
    let scrubbed = scrub_secret_text(
        "failed with My/Secret+Tok, My%2FSecret%2BTok, and My%2fSecret%2bTok in logs",
        Some(&bearer),
    );
    assert!(!scrubbed.contains("My/Secret+Tok"));
    assert!(!scrubbed.contains("My%2FSecret%2BTok"));
    assert!(!scrubbed.contains("My%2fSecret%2bTok"));
}

#[test]
fn sanitize_https_poster_url_enforces_https_and_rejects_metadata() {
    assert_eq!(
        sanitize_https_poster_url("https://a.ltrbxd.com/resized/film-poster/1.jpg").as_deref(),
        Some("https://a.ltrbxd.com/resized/film-poster/1.jpg")
    );
    assert!(sanitize_https_poster_url("http://insecure.example/a.jpg").is_none());
    assert!(sanitize_https_poster_url("javascript:alert(1)").is_none());
    assert!(sanitize_https_poster_url("https://169.254.169.254/latest").is_none());
    assert!(sanitize_https_poster_url("https://user:pass@cdn.example/a.jpg").is_none());
}

#[tokio::test]
async fn fetch_feed_bytes_hardens_redirects_ssrf_and_allowed_hosts() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv_a = MockServer::start().await;
    let srv_b = MockServer::start().await;
    let http = HttpClientFactory::new_default();
    let res = HttpResilience::new();

    // 1. Direct cloud metadata IPs (AWS EKS fd00:ec2::23 & Oracle 192.0.0.192) preserve SsrfBlockedError
    for url in [
        "http://[fd00:ec2::23]/creds",
        "http://192.0.0.192/opc/v2/instance/",
        "http://metadata.azure.internal/metadata/instance",
    ] {
        let err = fetch_feed_bytes(
            &http,
            &res,
            url,
            FeedFetchOptions {
                provider_label: "test",
                rate_limit_rps: 10,
                accept: "*/*",
                require_https: false,
                allowed_hosts: &[],
                auth_header: None,
                max_bytes: 1024,
            },
        )
        .await
        .unwrap_err();
        assert!(
            is_ssrf_blocked_error(err.as_ref()),
            "expected SsrfBlockedError for {url}, got: {err}"
        );
    }

    // 2. A -> B -> A redirect MUST NOT re-attach auth header on hop 3
    let secret = SecretString::from("Bearer aba-secret-999".to_string());
    Mock::given(method("GET"))
        .and(path("/aba-start"))
        .and(header("Authorization", "Bearer aba-secret-999"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/aba-bounce", srv_b.uri())),
        )
        .mount(&srv_a)
        .await;
    Mock::given(method("GET"))
        .and(path("/aba-bounce"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/aba-final", srv_a.uri())),
        )
        .mount(&srv_b)
        .await;
    Mock::given(method("GET"))
        .and(path("/aba-final"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&srv_a)
        .await;

    let body = fetch_feed_bytes(
        &http,
        &res,
        &format!("{}/aba-start", srv_a.uri()),
        FeedFetchOptions {
            provider_label: "test",
            rate_limit_rps: 20,
            accept: "*/*",
            require_https: false,
            allowed_hosts: &[],
            auth_header: Some(("Authorization", &secret)),
            max_bytes: 1024,
        },
    )
    .await
    .unwrap();
    assert_eq!(body, b"ok");
    let a_reqs = srv_a.received_requests().await.unwrap();
    let final_req = a_reqs.iter().find(|r| r.url.path() == "/aba-final").unwrap();
    assert!(
        !final_req.headers.contains_key("authorization"),
        "A -> B -> A redirect must not re-attach auth header"
    );

    // 3. >3 redirect hops rejected
    for i in 0..=3 {
        Mock::given(method("GET"))
            .and(path(format!("/hop-{i}")))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", format!("/hop-{}", i + 1)),
            )
            .mount(&srv_a)
            .await;
    }
    let hop_err = fetch_feed_bytes(
        &http,
        &res,
        &format!("{}/hop-0", srv_a.uri()),
        FeedFetchOptions {
            provider_label: "test",
            rate_limit_rps: 20,
            accept: "*/*",
            require_https: false,
            allowed_hosts: &[],
            auth_header: None,
            max_bytes: 1024,
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(hop_err.contains("maximum redirect limit"), "got: {hop_err}");

    // 4. 305 Use Proxy must NOT be followed
    Mock::given(method("GET"))
        .and(path("/use-proxy"))
        .respond_with(
            ResponseTemplate::new(305).insert_header("Location", format!("{}/aba-final", srv_a.uri())),
        )
        .mount(&srv_a)
        .await;
    let err_305 = fetch_feed_bytes(
        &http,
        &res,
        &format!("{}/use-proxy", srv_a.uri()),
        FeedFetchOptions {
            provider_label: "test",
            rate_limit_rps: 20,
            accept: "*/*",
            require_https: false,
            allowed_hosts: &[],
            auth_header: None,
            max_bytes: 1024,
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err_305.contains("305"), "305 must fail instead of redirecting: {err_305}");

    // 5. allowed_hosts enforced on redirect target & HTTPS->HTTP downgrade blocked
    Mock::given(method("GET"))
        .and(path("/to-evil"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "http://evil.example/payload"),
        )
        .mount(&srv_a)
        .await;
    let host_err = fetch_feed_bytes(
        &http,
        &res,
        &format!("{}/to-evil", srv_a.uri()),
        FeedFetchOptions {
            provider_label: "test",
            rate_limit_rps: 20,
            accept: "*/*",
            require_https: false,
            allowed_hosts: &["127.0.0.1"],
            auth_header: None,
            max_bytes: 1024,
        },
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(host_err.contains("allowed host list"), "got: {host_err}");

    // 6. Redirect to metadata preserves SsrfBlockedError
    Mock::given(method("GET"))
        .and(path("/to-meta"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "http://192.0.0.192/opc/v2/instance/"),
        )
        .mount(&srv_a)
        .await;
    let redir_meta_err = fetch_feed_bytes(
        &http,
        &res,
        &format!("{}/to-meta", srv_a.uri()),
        FeedFetchOptions {
            provider_label: "test",
            rate_limit_rps: 20,
            accept: "*/*",
            require_https: false,
            allowed_hosts: &[],
            auth_header: None,
            max_bytes: 1024,
        },
    )
    .await
    .unwrap_err();
    assert!(
        is_ssrf_blocked_error(redir_meta_err.as_ref()),
        "redirect to metadata must preserve SsrfBlockedError, got: {redir_meta_err}"
    );

    // 7. Monotonic HTTPS latching blocks https->http, http->https->http, control chars,
    //    and public-to-private redirect pivots (using literal public IP for offline determinism).
    let init_https = Url::parse("https://93.184.216.34/start").unwrap();
    let mut req_https = true;
    let mut auth_ok = true;
    assert!(
        resolve_redirect_target(
            &init_https,
            &init_https,
            "http://93.184.216.34/downgrade",
            true,
            &[],
            "test",
            &mut req_https,
            &mut auth_ok,
            None,
        )
        .await
        .is_err()
    );
    assert!(
        resolve_redirect_target(
            &init_https,
            &init_https,
            "https://93.184.216.34/\tnext",
            true,
            &[],
            "test",
            &mut req_https,
            &mut auth_ok,
            None,
        )
        .await
        .is_err(),
        "control characters in Location header must be rejected before join()"
    );
    let pivot_err = resolve_redirect_target(
        &init_https,
        &init_https,
        "https://127.0.0.1/internal",
        true,
        &[],
        "test",
        &mut req_https,
        &mut auth_ok,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        is_ssrf_blocked_error(pivot_err.as_ref()),
        "public-to-private redirect pivot must preserve SsrfBlockedError: {pivot_err}"
    );
    let init_http = Url::parse("http://93.184.216.34/start").unwrap();
    let mut upgraded_https = false;
    let mut auth_up = true;
    let hop1 = resolve_redirect_target(
        &init_http,
        &init_http,
        "https://93.184.216.34/secure",
        true,
        &[],
        "test",
        &mut upgraded_https,
        &mut auth_up,
        None,
    )
    .await
    .unwrap();
    assert!(upgraded_https, "http->https upgrade must latch require_https");
    assert!(!auth_up, "scheme change must strip auth");
    assert!(
        resolve_redirect_target(
            &init_http,
            &hop1,
            "http://93.184.216.34/downgrade",
            true,
            &[],
            "test",
            &mut upgraded_https,
            &mut auth_up,
            None,
        )
        .await
        .is_err(),
        "downgrade after http->https upgrade must be blocked"
    );
}

#[tokio::test]
async fn fetch_feed_bytes_latches_entered_public_and_blocks_private_poster_urls() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};

    // L2: sanitize_https_poster_url rejects private/loopback/single-label HTTPS URLs.
    assert!(sanitize_https_poster_url("https://127.0.0.1/poster.jpg").is_none());
    assert!(sanitize_https_poster_url("https://192.168.1.50/poster.jpg").is_none());
    assert!(sanitize_https_poster_url("https://internal/poster.jpg").is_none());
    assert!(sanitize_https_poster_url("https://8.8.8.8/poster.jpg").is_some());

    // H6: LAN -> public origin -> loopback redirect must be blocked monotonically.
    let lan_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "https://8.8.8.8/mid"))
        .mount(&lan_srv)
        .await;
    let init = Url::parse(&format!("{}/start", lan_srv.uri())).unwrap();
    let mut entered_public = is_public_origin_url(&init);
    assert!(!entered_public);
    let mut req_https = false;
    let mut auth_on = false;
    let hop1 = resolve_redirect_target(
        &init,
        &init,
        "https://8.8.8.8/mid",
        entered_public,
        &[],
        "test_lan_pivot",
        &mut req_https,
        &mut auth_on,
        None,
    )
    .await
    .unwrap();
    entered_public |= is_public_origin_url(&hop1);
    assert!(entered_public, "redirect to public IP must latch entered_public");
    let pivot_err = resolve_redirect_target(
        &init,
        &hop1,
        "https://127.0.0.1/internal",
        entered_public,
        &[],
        "test_lan_pivot",
        &mut req_https,
        &mut auth_on,
        None,
    )
    .await
    .expect_err("public hop must not pivot back to loopback");
    assert!(is_ssrf_blocked_error(pivot_err.as_ref()), "{pivot_err:?}");
}
