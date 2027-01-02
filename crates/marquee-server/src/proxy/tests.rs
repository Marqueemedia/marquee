//! Unit tests for reverse-proxy trust resolution, CSP3 `frame-ancestors`, and header parsing.
//!
//! Covers Cloudflare/XFF hop alignment, `obs-text` spoofing resistance, strict CIDR truncation,
//! strict CSP3 source validation, and `apply_general` env-default preservation and tightening.
//! Does *not* test HTTP routing or live middleware wiring (`router` tests).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::{HeaderMap, HeaderValue};
use marquee_core::GeneralSettings;

use super::validation::canonicalize_ip_net;
use super::{
    ProxyConfig, RequestContext, parse_public_url_strict, parse_trusted_proxies_strict,
    validate_frame_ancestors,
};

#[test]
fn cloudflare_connecting_ip_takes_precedence_over_xff_when_enabled() {
    let cfg = ProxyConfig {
        trusted_proxies: vec![canonicalize_ip_net("::ffff:127.0.0.1/128".parse().unwrap())],
        trust_cf_connecting_ip: true,
        ..Default::default()
    };

    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "172.68.10.5".parse().unwrap());
    headers.insert("cf-connecting-ip", "203.0.113.77".parse().unwrap());

    let ctx = RequestContext::from_headers(&cfg, IpAddr::V4(Ipv4Addr::LOCALHOST), &headers);
    assert!(ctx.is_trusted_proxy);
    assert_eq!(
        ctx.client_ip,
        Some("203.0.113.77".parse::<IpAddr>().unwrap())
    );

    let untrusted = RequestContext::from_headers(
        &cfg,
        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)),
        &headers,
    );
    assert!(!untrusted.is_trusted_proxy);
    assert_eq!(
        untrusted.client_ip,
        Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)))
    );
}

#[test]
fn all_proxy_connection_presets_resolve_origin_https_and_client_ip() {
    let direct = ProxyConfig::default();
    let mut spoofed = HeaderMap::new();
    spoofed.insert("host", "192.168.1.50:9898".parse().unwrap());
    spoofed.insert("x-forwarded-proto", "https".parse().unwrap());
    spoofed.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
    spoofed.insert("x-forwarded-for", "1.2.3.4".parse().unwrap());
    let ctx_direct = RequestContext::from_headers(
        &direct,
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
        &spoofed,
    );
    assert!(!ctx_direct.is_trusted_proxy);
    assert!(!ctx_direct.is_https);
    assert_eq!(
        ctx_direct.effective_origin().as_deref(),
        Some("http://192.168.1.50:9898")
    );
    assert_eq!(
        ctx_direct.client_ip,
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)))
    );

    let npm_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
        public_url: "https://marquee.example.com".to_string(),
        trusted_proxies: vec![
            "127.0.0.1/32".into(),
            "::1/128".into(),
            "172.16.0.0/12".into(),
            "10.0.0.0/8".into(),
            "192.168.0.0/16".into(),
        ],
        ..Default::default()
    });
    let mut npm_headers = HeaderMap::new();
    npm_headers.insert("host", "marquee:9898".parse().unwrap());
    npm_headers.insert("x-forwarded-proto", "https".parse().unwrap());
    npm_headers.insert("x-forwarded-host", "marquee.example.com".parse().unwrap());
    npm_headers.insert("x-forwarded-for", "203.0.113.42, 172.18.0.2".parse().unwrap());
    let ctx_npm = RequestContext::from_headers(
        &npm_cfg,
        IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2)),
        &npm_headers,
    );
    assert!(ctx_npm.is_trusted_proxy);
    assert!(ctx_npm.is_https);
    assert_eq!(
        ctx_npm.effective_origin().as_deref(),
        Some("https://marquee.example.com")
    );
    assert_eq!(
        ctx_npm.client_ip,
        Some("203.0.113.42".parse::<IpAddr>().unwrap())
    );

    let caddy_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
        public_url: "https://media.home.arpa".to_string(),
        trusted_proxies: vec!["127.0.0.1/32".into(), "::1/128".into(), "172.16.0.0/12".into()],
        ..Default::default()
    });
    let mut caddy_headers = HeaderMap::new();
    caddy_headers.insert("host", "media.home.arpa".parse().unwrap());
    caddy_headers.insert("x-forwarded-proto", "https".parse().unwrap());
    caddy_headers.insert("x-forwarded-for", "198.51.100.12".parse().unwrap());
    let ctx_caddy = RequestContext::from_headers(
        &caddy_cfg,
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        &caddy_headers,
    );
    assert!(ctx_caddy.is_trusted_proxy);
    assert!(ctx_caddy.is_https);
    assert_eq!(
        ctx_caddy.effective_origin().as_deref(),
        Some("https://media.home.arpa")
    );

    let traefik_cfg = ProxyConfig::default().apply_general(&GeneralSettings {
        public_url: "https://apps.example.com/marquee".to_string(),
        trusted_proxies: vec![
            "127.0.0.1/32".into(),
            "::1/128".into(),
            "172.16.0.0/12".into(),
            "10.0.0.0/8".into(),
        ],
        ..Default::default()
    });
    assert_eq!(traefik_cfg.base_path, "/marquee");
    assert_eq!(traefik_cfg.mounted_base_path, "");
    assert_eq!(traefik_cfg.cookie_path(), "/");
    let traefik_startup_cfg = ProxyConfig::from_env_and_general(Some(&GeneralSettings {
        public_url: "https://apps.example.com/marquee".to_string(),
        trusted_proxies: vec![
            "127.0.0.1/32".into(),
            "::1/128".into(),
            "172.16.0.0/12".into(),
            "10.0.0.0/8".into(),
        ],
        ..Default::default()
    }));
    assert_eq!(traefik_startup_cfg.mounted_base_path, "/marquee");
    assert_eq!(traefik_startup_cfg.cookie_path(), "/marquee");
}

#[test]
fn validate_frame_ancestors_enforces_strict_csp3_sources() {
    assert_eq!(validate_frame_ancestors("").unwrap(), "'self'");
    assert_eq!(validate_frame_ancestors("'none'").unwrap(), "'none'");
    assert_eq!(validate_frame_ancestors("'self'").unwrap(), "'self'");
    assert_eq!(
        validate_frame_ancestors("'self' https://dash.example.com:8443 https://*.homelab.local")
            .unwrap(),
        "'self' https://dash.example.com:8443 https://*.homelab.local"
    );
    assert!(validate_frame_ancestors("http://[::1]:8080").is_ok());

    for invalid in [
        "*",
        "http:",
        "https:",
        "http://*",
        "https://*",
        "*:*",
        "https://example.com/path",
        "https://example.com?a=1",
        "https://example.com#frag",
        "https://user:pass@example.com",
        "'none' 'self'",
        "'unsafe-inline'",
        "javascript:alert(1)",
        "data:text/html,x",
        "https://*.*.example.com",
    ] {
        assert!(
            validate_frame_ancestors(invalid).is_err(),
            "expected '{invalid}' to be rejected"
        );
    }
}

#[test]
fn apply_general_allows_tightening_frame_ancestors_to_self_and_truncates_cidrs() {
    let startup = ProxyConfig::from_env_values_and_general(
        Some("https://marquee.env.example/app"),
        Some("172.18.0.5/12"),
        Some("'self' https://dash.env.example"),
        false,
        None,
    );
    assert_eq!(
        startup.trusted_proxies[0].to_string(),
        "172.16.0.0/12",
        "CIDR host bits must be truncated"
    );
    assert_eq!(startup.frame_ancestors, "'self' https://dash.env.example");

    // Empty frame_ancestors preserves env default.
    let preserved = startup.apply_general(&GeneralSettings {
        frame_ancestors: "   ".to_string(),
        ..Default::default()
    });
    assert_eq!(preserved.frame_ancestors, "'self' https://dash.env.example");

    // Explicit "'self'" overrides env_frame_ancestors to tighten clickjacking policy (M-18).
    let tightened = startup.apply_general(&GeneralSettings {
        frame_ancestors: "'self'".to_string(),
        ..Default::default()
    });
    assert_eq!(tightened.frame_ancestors, "'self'");
    assert_eq!(
        tightened
            .frame_options_header
            .as_ref()
            .and_then(|v| v.to_str().ok()),
        Some("SAMEORIGIN")
    );

    // Invalid restored value preserves env default rather than wiping it.
    let bad_reload = startup.apply_general(&GeneralSettings {
        public_url: "ftp://invalid".to_string(),
        trusted_proxies: vec!["0.0.0.0/0".to_string()],
        frame_ancestors: "https:".to_string(),
        ..Default::default()
    });
    assert_eq!(
        bad_reload.public_origin.as_deref(),
        Some("https://marquee.env.example")
    );
    assert_eq!(bad_reload.trusted_proxies.len(), 1);
    assert_eq!(bad_reload.frame_ancestors, "'self' https://dash.env.example");
}

#[test]
fn parse_public_url_strict_and_trusted_proxies_strict_reject_invalid_values() {
    assert!(parse_public_url_strict("https://user:pass@marquee.example.com").is_err());
    assert!(parse_public_url_strict("https://marquee.example.com/app?foo=bar").is_err());
    assert!(parse_public_url_strict("https://marquee.example.com/app#frag").is_err());
    assert_eq!(
        parse_public_url_strict("https://marquee.example.com:443/app/").unwrap(),
        (
            Some("https://marquee.example.com".to_string()),
            "/app".to_string(),
            true
        )
    );
    assert_eq!(
        parse_trusted_proxies_strict(&["192.168.1.42/24".to_string()]).unwrap()[0].to_string(),
        "192.168.1.0/24"
    );
    assert!(parse_trusted_proxies_strict(&["0.0.0.0/0".to_string()]).is_err());
}

#[test]
fn xff_stops_at_malformed_entry_and_host_rejects_comma_injection() {
    let cfg = ProxyConfig::default().apply_general(&GeneralSettings {
        trusted_proxies: vec!["172.16.0.0/12".to_string()],
        ..Default::default()
    });
    let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "9.9.9.9, not-an-ip".parse().unwrap());
    headers.insert("host", "evil.com, good.com".parse().unwrap());
    headers.insert("user-agent", "Mozilla/5.0\tTest".parse().unwrap());
    let ctx = RequestContext::from_headers(&cfg, peer, &headers);
    assert_eq!(ctx.client_ip, Some(peer));
    assert_eq!(ctx.effective_host, None);
    assert_eq!(ctx.user_agent.as_deref(), Some("Mozilla/5.0Test"));
}

#[test]
fn effective_host_prefers_public_url_then_host_over_injected_xfh() {
    let cfg_no_public = ProxyConfig::from_env_values_and_general(
        None,
        Some("172.16.0.0/12"),
        None,
        false,
        None,
    );
    let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

    let mut h = HeaderMap::new();
    h.insert("host", "media.local".parse().unwrap());
    h.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
    h.insert("x-forwarded-proto", "https".parse().unwrap());
    let ctx = RequestContext::from_headers(&cfg_no_public, peer, &h);
    assert_eq!(ctx.effective_host.as_deref(), Some("media.local"));

    let mut no_host = HeaderMap::new();
    no_host.insert("x-forwarded-host", "fallback.local".parse().unwrap());
    no_host.insert("x-forwarded-proto", "https".parse().unwrap());
    let ctx_fb = RequestContext::from_headers(&cfg_no_public, peer, &no_host);
    assert_eq!(ctx_fb.effective_host.as_deref(), Some("fallback.local"));

    let cfg_with_public = ProxyConfig::from_env_values_and_general(
        Some("https://public.example.com:8443"),
        Some("172.16.0.0/12"),
        None,
        false,
        None,
    );
    let mut h2 = HeaderMap::new();
    h2.insert("host", "marquee:9898".parse().unwrap());
    h2.insert("x-forwarded-host", "evil.example.com".parse().unwrap());
    h2.insert("x-forwarded-proto", "https".parse().unwrap());
    let ctx_pub = RequestContext::from_headers(&cfg_with_public, peer, &h2);
    assert_eq!(
        ctx_pub.effective_host.as_deref(),
        Some("public.example.com:8443")
    );
    let mut h_lan = HeaderMap::new();
    h_lan.insert("host", "192.168.1.50:9897".parse().unwrap());
    let ctx_lan = RequestContext::from_headers(&cfg_with_public, peer, &h_lan);
    assert_eq!(ctx_lan.effective_host.as_deref(), Some("192.168.1.50:9897"));
    assert!(!ctx_lan.is_https);
}

#[test]
fn x_forwarded_proto_aligns_with_trusted_proxy_hops_and_blocks_spoofing() {
    let cfg = ProxyConfig::from_env_values_and_general(
        None,
        Some("172.16.0.0/12, 10.0.0.0/8"),
        None,
        false,
        None,
    );
    let inner_proxy = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

    let mut two_hop = HeaderMap::new();
    two_hop.insert("x-forwarded-for", "203.0.113.10, 10.0.0.5".parse().unwrap());
    two_hop.insert("x-forwarded-proto", "https, http".parse().unwrap());
    let ctx_two = RequestContext::from_headers(&cfg, inner_proxy, &two_hop);
    assert!(ctx_two.is_https);
    assert_eq!(
        ctx_two.client_ip,
        Some("203.0.113.10".parse::<IpAddr>().unwrap())
    );

    let mut spoofed_one_hop = HeaderMap::new();
    spoofed_one_hop.insert("x-forwarded-for", "203.0.113.10".parse().unwrap());
    spoofed_one_hop.insert("x-forwarded-proto", "https, http".parse().unwrap());
    let ctx_spoof_one = RequestContext::from_headers(&cfg, inner_proxy, &spoofed_one_hop);
    assert!(!ctx_spoof_one.is_https);

    let mut spoofed_two_hop = HeaderMap::new();
    spoofed_two_hop.insert("x-forwarded-for", "203.0.113.10, 10.0.0.5".parse().unwrap());
    spoofed_two_hop.insert("x-forwarded-proto", "https, http, http".parse().unwrap());
    let ctx_spoof_two = RequestContext::from_headers(&cfg, inner_proxy, &spoofed_two_hop);
    assert!(!ctx_spoof_two.is_https);
}

#[test]
fn obs_text_bytes_on_left_do_not_poison_rightmost_proxy_xff_or_xfp() {
    let cfg = ProxyConfig::from_env_values_and_general(
        None,
        Some("172.16.0.0/12, 10.0.0.0/8"),
        None,
        false,
        None,
    );
    let peer = IpAddr::V4(Ipv4Addr::new(172, 18, 0, 2));

    let mut h = HeaderMap::new();
    h.insert(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"\x80, 198.51.100.7").unwrap(),
    );
    h.insert(
        "x-forwarded-proto",
        HeaderValue::from_bytes(b"\x80, https").unwrap(),
    );
    let ctx = RequestContext::from_headers(&cfg, peer, &h);
    assert_eq!(
        ctx.client_ip,
        Some("198.51.100.7".parse::<IpAddr>().unwrap())
    );
    assert!(ctx.is_https);

    let mut h2 = HeaderMap::new();
    h2.append(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"9.9.9.9, \x80").unwrap(),
    );
    h2.append(
        "x-forwarded-for",
        HeaderValue::from_bytes(b"10.0.0.5").unwrap(),
    );
    let ctx2 = RequestContext::from_headers(&cfg, peer, &h2);
    assert_eq!(
        ctx2.client_ip,
        Some("10.0.0.5".parse::<IpAddr>().unwrap()),
        "must stop at obs-text byte rather than walking past into spoofed 9.9.9.9"
    );
}

#[test]
fn host_rejects_port_zero() {
    let cfg = ProxyConfig::default();
    let mut headers = HeaderMap::new();
    headers.insert("host", "example.com:0".parse().unwrap());
    let ctx = RequestContext::from_headers(&cfg, IpAddr::V4(Ipv4Addr::LOCALHOST), &headers);
    assert_eq!(ctx.effective_host, None);
}

#[test]
fn request_origin_normalizes_origin_falls_back_to_referer_and_rejects_ambiguous_origin() {
    let cfg = ProxyConfig::default();
    let peer = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 19));

    let mut valid = HeaderMap::new();
    valid.insert("origin", "https://marquee.example.com:443".parse().unwrap());
    assert_eq!(
        RequestContext::from_headers(&cfg, peer, &valid)
            .request_origin
            .as_deref(),
        Some("https://marquee.example.com")
    );

    let mut lan = HeaderMap::new();
    lan.insert("origin", "http://192.168.0.19:9898".parse().unwrap());
    assert_eq!(
        RequestContext::from_headers(&cfg, peer, &lan)
            .request_origin
            .as_deref(),
        Some("http://192.168.0.19:9898")
    );

    // Duplicate or malformed Origin must not fall back to Referer.
    let mut dup = HeaderMap::new();
    dup.append("origin", "http://192.168.0.19:9898".parse().unwrap());
    dup.append("origin", "https://marquee.example.com".parse().unwrap());
    dup.insert("referer", "https://marquee.example.com/login".parse().unwrap());
    assert_eq!(RequestContext::from_headers(&cfg, peer, &dup).request_origin, None);

    let mut malformed = HeaderMap::new();
    malformed.insert("origin", "https://marquee.example.com/path".parse().unwrap());
    malformed.insert("referer", "https://marquee.example.com/login".parse().unwrap());
    assert_eq!(
        RequestContext::from_headers(&cfg, peer, &malformed).request_origin,
        None
    );

    // Referer fallback applies when Origin is absent.
    let mut ref_only = HeaderMap::new();
    ref_only.insert(
        "referer",
        "https://marquee.example.com:443/login?redirect=/".parse().unwrap(),
    );
    assert_eq!(
        RequestContext::from_headers(&cfg, peer, &ref_only)
            .request_origin
            .as_deref(),
        Some("https://marquee.example.com")
    );
}
