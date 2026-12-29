//! Unit tests for SSRF IP/hostname classification, IPv6-transition unwrapping, and redirect guards.
//!
//! Covers metadata/non-public IPv4 and IPv6 ranges (NAT64, 6to4, Teredo, SIIT), single-label
//! Docker hostnames, proxy target checks, public backchannel checks, and redirect validation.

use super::*;

#[test]
fn blocks_cloud_metadata_ips_and_allows_lan_ips() {
    assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(
        169, 254, 169, 254
    ))));
    assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(
        100, 100, 100, 200
    ))));
    assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
    assert!(is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::BROADCAST)));
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0xfe80, 0, 0, 0, 0, 0, 0, 1
    ))));
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254
    ))));
    // NAT64 64:ff9b::169.254.169.254
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0x0064, 0xff9b, 0, 0, 0, 0, 0xa9fe, 0xa9fe
    ))));
    // Local-use NAT64 64:ff9b:1::169.254.169.254
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0x0064, 0xff9b, 0x0001, 0, 0, 0, 0xa9fe, 0xa9fe
    ))));
    // 6to4 2002:a9fe:a9fe::1
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0x2002, 0xa9fe, 0xa9fe, 0, 0, 0, 0, 1
    ))));
    // Deprecated IPv4-compatible ::169.254.169.254 (::1 loopback stays allowed)
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0, 0, 0, 0, 0, 0, 0xa9fe, 0xa9fe
    ))));
    assert!(!is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    // Teredo 2001:0000:: embedding inverted 169.254.169.254 (~0xa9fe = 0x5601)
    assert!(is_blocked_metadata_ip(IpAddr::V6(Ipv6Addr::new(
        0x2001, 0x0000, 0, 0, 0, 0, 0x5601, 0x5601
    ))));

    // Standard homelab LAN / localhost remain allowed for metadata-only checks.
    assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(
        127, 0, 0, 1
    ))));
    assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(
        192, 168, 1, 50
    ))));
    assert!(!is_blocked_metadata_ip(IpAddr::V4(Ipv4Addr::new(
        10, 0, 0, 5
    ))));
}

#[test]
fn non_public_ip_blocks_ipv6_transitions_and_special_ranges() {
    for raw in [
        "64:ff9b::127.0.0.1",
        "64:ff9b::10.0.0.5",
        "64:ff9b:1::1",
        "::ffff:0:127.0.0.1",
        "::127.0.0.1",
        "2002:7f00:0001::1",
        "2001:0000::80ff:fffe", // Teredo embedding 127.0.0.1 (~0x7f00 = 0x80ff, ~0x0001 = 0xfffe)
        "fec0::1",
        "100::1",
        "2001:2::1",
        "2001:10::1",
        "2001:20::1",
        "198.18.0.1",
        "192.0.0.1",
        "192.88.99.1",
        "240.0.0.1",
    ] {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(
            is_non_public_ip(ip),
            "expected {raw} to be classified as non-public"
        );
    }
    assert!(!is_non_public_ip("8.8.8.8".parse().unwrap()));
    assert!(!is_non_public_ip("2606:4700:4700::1111".parse().unwrap()));
}

#[test]
fn public_origin_url_rejects_single_label_and_home_arpa() {
    assert!(!is_public_origin_url(&Url::parse("http://prowlarr:9696/feed").unwrap()));
    assert!(!is_public_origin_url(&Url::parse("http://sonarr.home.arpa/api").unwrap()));
    assert!(!is_public_origin_url(&Url::parse("http://localhost:8080/").unwrap()));
    assert!(!is_public_origin_url(&Url::parse("http://127.0.0.1:8080/").unwrap()));
    assert!(!is_public_origin_url(&Url::parse("http://[64:ff9b::10.0.0.5]/").unwrap()));
    assert!(is_public_origin_url(&Url::parse("https://api.github.com/").unwrap()));
    assert!(is_public_origin_url(&Url::parse("https://8.8.8.8/").unwrap()));
}

#[test]
fn rejects_metadata_urls_and_checks_origin_equality() {
    assert!(reject_cloud_metadata_url("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(reject_cloud_metadata_url("http://metadata.google.internal/").is_err());
    assert!(reject_cloud_metadata_url("http://metadata/").is_err());
    assert!(reject_cloud_metadata_url("file:///etc/passwd").is_err());
    assert!(reject_cloud_metadata_url("http://192.168.1.50:8080/api").is_ok());

    assert!(same_url_origin(
        "HTTPS://Sonarr.local./api",
        "https://sonarr.local:443/other"
    ));
    assert!(!same_url_origin(
        "http://sonarr.local:8989",
        "http://sonarr.local:8990"
    ));
    assert!(!same_url_origin("file:///a", "file:///b"));
}

#[tokio::test]
async fn resolve_and_check_ssrf_blocks_metadata_and_allows_loopback() {
    for blocked in [
        "http://169.254.169.254/latest/meta-data/",
        "http://192.0.0.192/opc/v2/instance/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://metadata.azure.internal/metadata/instance",
        "http://[::ffff:169.254.169.254]/feed.json",
        "http://[fd00:ec2::23]/2023-01-01/token",
    ] {
        let err = resolve_and_check_ssrf(blocked).await.unwrap_err();
        assert!(
            is_ssrf_blocked_error(err.as_ref()),
            "expected SsrfBlockedError for {blocked}, got: {err}"
        );
    }

    let ok_url = resolve_and_check_ssrf("http://127.0.0.1:8080/list.json")
        .await
        .unwrap();
    assert_eq!(ok_url.host_str(), Some("127.0.0.1"));
}

#[tokio::test]
async fn proxy_target_ssrf_blocks_metadata_addrs_and_allows_loopback() {
    let meta_err = reject_blocked_metadata_addrs(&[
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), 443),
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)), 80),
    ])
    .unwrap_err();
    assert!(is_ssrf_blocked_error(meta_err.as_ref()));

    assert!(
        reject_blocked_metadata_addrs(&[SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            8080
        )])
        .is_ok()
    );

    let literal_err = check_proxy_target_ssrf("http://169.254.169.254/latest/meta-data/")
        .await
        .unwrap_err();
    assert!(is_ssrf_blocked_error(literal_err.as_ref()));

    let ipv6_err = check_proxy_target_ssrf("http://[fd00:ec2::254]/latest/")
        .await
        .unwrap_err();
    assert!(is_ssrf_blocked_error(ipv6_err.as_ref()));

    assert!(check_proxy_target_ssrf("http://127.0.0.1:9117/api").await.is_ok());
    assert!(check_proxy_target_ssrf("http://examplehidden.onion/api").await.is_ok());
    assert!(
        check_proxy_target_ssrf("http://metadata.google.internal./api")
            .await
            .is_err(),
        "trailing-dot metadata hostname must be blocked even through a proxy"
    );
}

#[test]
fn ssrf_blocks_alternate_ip_encodings_ipv6_mappings_and_non_http_schemes() {
    for blocked in [
        "http://2852039166/latest/meta-data/",
        "http://0xa9fea9fe/latest/meta-data/",
        "http://0251.0376.0251.0376/latest/",
        "http://169.254.43518/latest/meta-data/",
        "http://0.0.0.0/",
        "http://0/",
        "http://100.100.100.200/latest/meta-data/",
        "http://[::ffff:169.254.169.254]/latest/",
        "http://[::ffff:a9fe:a9fe]/latest/",
        "http://[::ffff:0.0.0.0]/",
        "http://[64:ff9b::169.254.169.254]/latest/",
        "http://[::169.254.169.254]/latest/",
        "http://[fe80::1]/",
        "http://[::]/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://metadata.google.internal./computeMetadata/v1/",
        "file:///etc/passwd",
        "gopher://127.0.0.1:70/_GET",
        "ftp://example.com/file",
        "javascript:alert(1)",
    ] {
        assert!(
            reject_cloud_metadata_url(blocked).is_err(),
            "expected SSRF block for {blocked}"
        );
    }

    for allowed in [
        "http://127.0.0.1:8080/api",
        "http://[::1]:8080/api",
        "http://localhost:8080/api",
        "http://192.168.1.50:32400/",
        "http://10.0.0.5:8989/api/v3/system/status",
    ] {
        assert!(
            reject_cloud_metadata_url(allowed).is_ok(),
            "expected homelab address to be allowed: {allowed}"
        );
    }
}

#[tokio::test]
async fn validate_public_backchannel_url_enforces_scheme_and_creds() {
    assert!(
        validate_public_backchannel_url(&Url::parse("ftp://8.8.8.8/jwks").unwrap())
            .await
            .is_err()
    );
    assert!(
        validate_public_backchannel_url(&Url::parse("https://u:p@8.8.8.8/token").unwrap())
            .await
            .is_err()
    );
    assert!(
        validate_public_backchannel_url(&Url::parse("https://[64:ff9b::10.0.0.5]/token").unwrap())
            .await
            .is_err()
    );
    assert!(
        validate_public_backchannel_url(&Url::parse("https://8.8.8.8/token").unwrap())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn validate_redirect_target_blocks_downgrade_credentials_controls_and_private_ips() {
    let public_https = Url::parse("https://api.example.com/v1/resource").unwrap();

    assert!(
        validate_redirect_target(&public_https, "http://cdn.example.com/file", true)
            .await
            .is_err(),
        "https -> http downgrade must be blocked"
    );
    assert!(
        validate_redirect_target(
            &public_https,
            "https://user:pass@cdn.example.com/file",
            true
        )
        .await
        .is_err(),
        "embedded credentials in redirect target must be blocked"
    );
    assert!(
        validate_redirect_target(
            &public_https,
            "https://cdn.example.com/file\r\nX-Injected: 1",
            true
        )
        .await
        .is_err(),
        "control characters in Location header must be blocked"
    );
    for blocked in [
        "https://127.0.0.1/internal",
        "https://10.0.0.5/internal",
        "https://100.64.0.1/internal",
        "https://[64:ff9b::127.0.0.1]/internal",
        "https://[2002:7f00:0001::1]/internal",
    ] {
        assert!(
            validate_redirect_target(&public_https, blocked, true)
                .await
                .is_err(),
            "redirect from public origin to {blocked} must be blocked"
        );
    }
    assert!(
        validate_redirect_target(&public_https, "https://169.254.169.254/latest", false)
            .await
            .is_err(),
        "redirect to cloud metadata IP must always be blocked"
    );
    let ok = validate_redirect_target(&public_https, "https://8.8.8.8/ok", true)
        .await
        .unwrap();
    assert_eq!(ok.as_str(), "https://8.8.8.8/ok");
}

#[tokio::test]
async fn ipv6_allowlist_base_url_control_chars_and_public_proxy_policy() {
    // L2: IPv6 Global Unicast allowlist rejects RFC 9637 doc, 5f00::/16, 100:0:0:1::/64, SIIT.
    for ip_str in [
        "3fff::1",
        "5f00::1",
        "100:0:0:1::1",
        "::ffff:0:8.8.8.8",
        "2001:db8::1",
    ] {
        let ip: IpAddr = ip_str.parse().unwrap();
        assert!(is_non_public_ip(ip), "{ip_str} must be non-public");
    }
    assert!(!is_non_public_ip("2606:4700:4700::1111".parse().unwrap()));
    assert!(!is_non_public_ip("64:ff9b::8.8.8.8".parse().unwrap()));

    // M2: validate_base_url rejects ASCII control characters and returns canonicalized URL.
    assert!(validate_base_url("https://relay.example\r\n/v3", "https://default.example").is_err());
    assert!(validate_base_url("https://relay.example\t/v3", "https://default.example").is_err());
    assert_eq!(
        validate_base_url("HTTPS://RELAY.EXAMPLE/v3/", "https://default.example").unwrap(),
        "https://relay.example/v3"
    );

    // H5: public-only proxy policy blocks loopback/RFC1918/single-label while allowing public IP.
    for blocked in [
        "https://127.0.0.1/dl.torrent",
        "https://10.0.0.5/dl.torrent",
        "http://internal-service/dl.torrent",
        "https://service.local/dl.torrent",
    ] {
        let err = check_proxy_target_ssrf_with_policy(blocked, true)
            .await
            .expect_err(&format!("{blocked} must be blocked under require_public"));
        assert!(is_ssrf_blocked_error(err.as_ref()), "{blocked} -> {err:?}");
    }
    assert!(
        check_proxy_target_ssrf_with_policy("https://8.8.8.8/dl.torrent", true)
            .await
            .is_ok()
    );
}
