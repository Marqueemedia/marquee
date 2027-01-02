use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Method, Request, StatusCode, header},
};
use chrono::{Duration, Utc};
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

use marquee_core::{
    AuditContext, AutomationSettings, CreateLibraryInput, CreateUserInput,
    CreateVersionTargetInput, GrabReleaseRequest, SaveDownloadClientInput, SaveIndexerInput,
    SaveQualityProfileInput, UpsertMovieInput,
};
use marquee_domain::quality::QualityTierConfig;
use marquee_domain::{
    DownloadClientType, DownloadProtocol, IndexerProtocol, MediaType, MinimumAvailability,
    MonitorPreset, ProfileMode, ScanProfileMode, SourceKind, VirtualMediaType,
};
use marquee_server::ProxyConfig;

use super::common::{boot_admin_env, get_json, send, send_json, send_with_raw};

#[tokio::test]
async fn failed_api_key_and_bearer_rate_limiting_spans_v1_and_v3_without_throttling_valid_keys() {
    let (_dir, _runtime, app, _admin, valid_key) =
        boot_admin_env("wave4_ratelimit.sqlite", ProxyConfig::default()).await;

    let peer_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42)), 50000);
    let peer_v6_mapped = SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc633, 0x642a)),
        50001,
    );
    let other_peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99)), 50002);

    // Exhaust the 10-burst failed credential bucket across /api/v1 (X-Api-Key + Bearer) and /api/v3.
    for i in 0..5 {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/api/v1/dashboard")
            .header("x-api-key", format!("mqk_wrong_v1_{i}"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer_v4));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }
    for i in 0..5 {
        let mut req = Request::builder()
            .method(Method::GET)
            .uri("/api/v3/system/status")
            .header(header::AUTHORIZATION, format!("Bearer mqk_wrong_v3_{i}"))
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer_v6_mapped));
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    }

    // 11th invalid attempt on /api/v1 from IPv4-mapped IPv6 hits 429 + Retry-After!
    let mut req_v1_429 = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/dashboard")
        .header(header::AUTHORIZATION, "Bearer mqk_wrong_overflow")
        .body(Body::empty())
        .unwrap();
    req_v1_429.extensions_mut().insert(ConnectInfo(peer_v6_mapped));
    let res_v1_429 = app.clone().oneshot(req_v1_429).await.unwrap();
    assert_eq!(res_v1_429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res_v1_429.headers().contains_key(header::RETRY_AFTER));

    // Invalid attempt on /api/v3 from the same IPv4 also returns 429 + Retry-After!
    let mut req_v3_429 = Request::builder()
        .method(Method::GET)
        .uri("/api/v3/system/status?apikey=mqk_wrong_query")
        .body(Body::empty())
        .unwrap();
    req_v3_429.extensions_mut().insert(ConnectInfo(peer_v4));
    let res_v3_429 = app.clone().oneshot(req_v3_429).await.unwrap();
    assert_eq!(res_v3_429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res_v3_429.headers().contains_key(header::RETRY_AFTER));

    // Once an IP trips the failed-credential quota, the 60s pre-auth cooldown rejects further
    // API-key attempts from that IP (v1 and v3) with 429 + Retry-After before touching ReadDb.
    let mut req_v1_blocked = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/dashboard")
        .header("x-api-key", &valid_key)
        .body(Body::empty())
        .unwrap();
    req_v1_blocked.extensions_mut().insert(ConnectInfo(peer_v4));
    let res_v1_blocked = app.clone().oneshot(req_v1_blocked).await.unwrap();
    assert_eq!(res_v1_blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res_v1_blocked.headers().contains_key(header::RETRY_AFTER));

    let mut req_v3_blocked = Request::builder()
        .method(Method::GET)
        .uri("/api/v3/system/status")
        .header("x-api-key", &valid_key)
        .body(Body::empty())
        .unwrap();
    req_v3_blocked
        .extensions_mut()
        .insert(ConnectInfo(peer_v6_mapped));
    let res_v3_blocked = app.clone().oneshot(req_v3_blocked).await.unwrap();
    assert_eq!(res_v3_blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res_v3_blocked.headers().contains_key(header::RETRY_AFTER));

    // A different IP is unaffected: valid keys succeed (200) on both v1 and v3, and its first
    // invalid attempt still returns 401.
    let mut req_other_v1_ok = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/dashboard")
        .header("x-api-key", &valid_key)
        .body(Body::empty())
        .unwrap();
    req_other_v1_ok
        .extensions_mut()
        .insert(ConnectInfo(other_peer));
    let res_other_v1_ok = app.clone().oneshot(req_other_v1_ok).await.unwrap();
    assert_eq!(res_other_v1_ok.status(), StatusCode::OK);

    let mut req_other_v3_ok = Request::builder()
        .method(Method::GET)
        .uri("/api/v3/system/status")
        .header("x-api-key", &valid_key)
        .body(Body::empty())
        .unwrap();
    req_other_v3_ok
        .extensions_mut()
        .insert(ConnectInfo(other_peer));
    let res_other_v3_ok = app.clone().oneshot(req_other_v3_ok).await.unwrap();
    assert_eq!(res_other_v3_ok.status(), StatusCode::OK);

    let mut req_other = Request::builder()
        .method(Method::GET)
        .uri("/api/v1/dashboard")
        .header("x-api-key", "mqk_wrong_other_ip")
        .body(Body::empty())
        .unwrap();
    req_other.extensions_mut().insert(ConnectInfo(other_peer));
    let res_other = app.oneshot(req_other).await.unwrap();
    assert_eq!(res_other.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn calendar_feed_token_auto_generates_authenticates_ics_and_rotates_with_rbac_and_csrf() {
    let (_dir, runtime, app, admin, admin_key) =
        boot_admin_env("wave4_ical_token.sqlite", ProxyConfig::default()).await;

    // Create a Viewer user (has library.view + calendar.view, but NOT system.settings or library.manage).
    let roles = runtime.iam.list_roles().await.unwrap();
    let viewer_role = roles.iter().find(|r| r.name == "Viewer").unwrap();
    let viewer = runtime
        .iam
        .create_user(
            CreateUserInput {
                username: "cal_viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("ViewerPass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, viewer_key) = runtime
        .auth
        .create_api_key(viewer.id, "Viewer Key", None)
        .await
        .unwrap();

    // 1. Full OpenAPI document advertises both cookie-only calendar feed-token endpoints,
    //    while the curated public runtime spec intentionally omits them.
    let full_openapi = serde_json::to_value(marquee_server::openapi_document()).unwrap();
    assert!(
        full_openapi["paths"]
            .get("/api/v1/calendar/feed-token")
            .is_some()
    );
    assert!(
        full_openapi["paths"]
            .get("/api/v1/calendar/feed-token/rotate")
            .is_some()
    );
    let (st, public_openapi) = get_json(&app, "/api/v1/openapi.json").await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        public_openapi["paths"]
            .get("/api/v1/calendar/feed-token")
            .is_none()
    );
    assert!(public_openapi["paths"].get("/api/v1/calendar/feed.ics").is_some());

    // 2. Unauthenticated feed.ics is rejected with 401.
    let (st, _, _, _) =
        send_with_raw(&app, Method::GET, "/api/v1/calendar/feed.ics", &[], None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 3. API keys (even Admin or Viewer) cannot read or rotate calendar feed tokens (`SessionUser` required).
    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/calendar/feed-token",
        Some(&viewer_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = send_json(
        &app,
        Method::GET,
        "/api/v1/calendar/feed-token",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 4. API keys (even Admin or Viewer) cannot rotate/mint calendar feed tokens (`SessionUser` required).
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/calendar/feed-token/rotate",
        Some(&viewer_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/calendar/feed-token/rotate",
        Some(&admin_key),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 5. Log in interactively as viewer; GET /calendar/feed-token is strictly read-only (`ReadDb`)
    //    and returns `null` before minting (`F-09`).
    let (_, viewer_cookie_opt, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "cal_viewer", "password": "ViewerPass123!" })),
    )
    .await;
    let viewer_cookie = viewer_cookie_opt.expect("viewer session cookie");
    let (st, _, tok_body) = send(
        &app,
        Method::GET,
        "/api/v1/calendar/feed-token",
        &[("Cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        tok_body["token"].is_null(),
        "GET /calendar/feed-token must not auto-generate on ReadDb: {tok_body}"
    );

    // Cookie-auth rotate without X-Requested-With fails CSRF (403).
    let (st_no_csrf, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/calendar/feed-token/rotate",
        &[("Cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(st_no_csrf, StatusCode::FORBIDDEN);

    // 6. Viewer with interactive session + CSRF mints their own personal token (`calendar.view`).
    let (st_rot1, rot_body1) = {
        let (st, _, body) = send(
            &app,
            Method::POST,
            "/api/v1/calendar/feed-token/rotate",
            &[("Cookie", &viewer_cookie), ("X-Requested-With", "Marquee")],
            None,
        )
        .await;
        (st, body)
    };
    assert_eq!(st_rot1, StatusCode::OK);
    let token1 = rot_body1["token"].as_str().unwrap().to_string();
    assert!(token1.starts_with("mqc_"));

    // Subsequent interactive GET returns the user's minted token; feed.ics accepts it without cookie/API key.
    let (st, _, tok_after) = send(
        &app,
        Method::GET,
        "/api/v1/calendar/feed-token",
        &[("Cookie", &viewer_cookie)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(tok_after["token"].as_str(), Some(token1.as_str()));

    let (st, _, raw_ics, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/calendar/feed.ics?token={token1}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(raw_ics.contains("BEGIN:VCALENDAR"));

    // Invalid ?token= is rejected with 401; normal API key auth still works.
    let (st, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/calendar/feed.ics?token=mqc_bogus",
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, _, raw_ics_hdr, _) = send_with_raw(
        &app,
        Method::GET,
        "/api/v1/calendar/feed.ics",
        &[("X-Api-Key", &viewer_key)],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(raw_ics_hdr.contains("BEGIN:VCALENDAR"));

    // 7. Admin has an isolated personal token; rotating Viewer's token invalidates Viewer's old
    //    token without affecting Admin's token, and disabling Viewer immediately invalidates Viewer's token!
    let (_, admin_cookie_opt, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    let admin_cookie = admin_cookie_opt.expect("admin session cookie");
    let (st_admin_rot, _, admin_rot_body) = send(
        &app,
        Method::POST,
        "/api/v1/calendar/feed-token/rotate",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_admin_rot, StatusCode::OK);
    let admin_token = admin_rot_body["token"].as_str().unwrap().to_string();
    assert_ne!(admin_token, token1);

    let (st_rot2, _, rot_body2) = send(
        &app,
        Method::POST,
        "/api/v1/calendar/feed-token/rotate",
        &[("Cookie", &viewer_cookie), ("X-Requested-With", "Marquee")],
        None,
    )
    .await;
    assert_eq!(st_rot2, StatusCode::OK);
    let token2 = rot_body2["token"].as_str().unwrap().to_string();
    assert_ne!(token1, token2);

    let (st_old, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/calendar/feed.ics?token={token1}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st_old, StatusCode::UNAUTHORIZED);

    let (st_new, _, raw_ics_new, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/calendar/feed.ics?token={token2}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st_new, StatusCode::OK);
    assert!(raw_ics_new.contains("BEGIN:VCALENDAR"));

    // Disabling Viewer immediately revokes Viewer's feed token while Admin's token still works.
    runtime
        .iam
        .update_user(
            viewer.id,
            marquee_core::UpdateUserInput {
                username: None,
                email: None,
                password: None,
                role_ids: None,
                disabled: Some(true),
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (st_disabled, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/calendar/feed.ics?token={token2}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st_disabled, StatusCode::UNAUTHORIZED);

    let (st_admin_ok, _, _, _) = send_with_raw(
        &app,
        Method::GET,
        &format!("/api/v1/calendar/feed.ics?token={admin_token}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st_admin_ok, StatusCode::OK);
}

#[tokio::test]
async fn route_vec_bounds_reject_oversized_iam_security_and_auth_settings_arrays() {
    let (_dir, _runtime, app, admin, _admin_key) =
        boot_admin_env("wave4_vec_bounds.sqlite", ProxyConfig::default()).await;

    let (_, admin_cookie_opt, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "admin", "password": "StrongPassword123!" })),
    )
    .await;
    let admin_cookie = admin_cookie_opt.expect("admin cookie");

    // 1. IAM create_user role_ids > 64 -> 400 (requires cookie session)
    let many_roles: Vec<i64> = (1..=65).collect();
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "too_many_roles",
            "password": "StrongPassword123!",
            "role_ids": many_roles
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 2. IAM set_user_overrides > 128 -> 400 (requires cookie session)
    let many_overrides: Vec<_> = (0..129)
        .map(|i| json!({ "permission": format!("p.{i}"), "effect": "grant" }))
        .collect();
    let (st, _, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/iam/users/{}/overrides", admin.user_id),
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({ "overrides": many_overrides })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 3. IAM create_role permissions > 128 -> 400 (requires cookie session)
    let many_perms: Vec<String> = (0..129).map(|i| format!("perm.{i}")).collect();
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/roles",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({
            "name": "HugeRole",
            "permissions": many_perms
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 4. Security create_api_key scopes > 64 -> 400 (requires cookie session)
    let many_scopes: Vec<String> = (0..65).map(|i| format!("scope.{i}")).collect();
    let (st, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({
            "name": "HugeScopeKey",
            "scopes": many_scopes
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 5. Settings auth plex.allowed_machine_ids > 128 -> 400 (requires cookie session)
    let many_machines: Vec<String> = (0..129).map(|i| format!("machine-{i}")).collect();
    let (st, _, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/auth",
        &[("Cookie", &admin_cookie), ("X-Requested-With", "Marquee")],
        Some(json!({
            "local_auth_enabled": true,
            "session_lifetime_days": 30,
            "plex": {
                "enabled": false,
                "auto_provision": false,
                "default_role": "User",
                "require_server_access": true,
                "allowed_machine_ids": many_machines
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn automation_settings_enforces_max_concurrent_downloads_and_sweep_controls() {
    let (dir, runtime, _app, _admin, _key) =
        boot_admin_env("wave4_automation.sqlite", ProxyConfig::default()).await;

    let root_path = dir.path().join("movies");
    let blackhole_dir = dir.path().join("blackhole");
    std::fs::create_dir_all(&root_path).unwrap();
    std::fs::create_dir_all(&blackhole_dir).unwrap();

    let prof = runtime
        .quality
        .create_profile(SaveQualityProfileInput {
            default_label: None,
            name: "Wave4 1080p".to_string(),
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Advanced,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 10_000,
            min_upgrade_increment: 1,
            qualities: vec![QualityTierConfig {
                name: "Bluray-1080p".to_string(),
                allowed: true,
                min_mb_per_min: None,
                max_mb_per_min: None,
                preferred_mb_per_min: None,
                group: None,
            }],
            format_scores: std::collections::BTreeMap::new(),
            simple_config: None,
        })
        .await
        .unwrap();
    let lib = runtime
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: Some(prof.id),
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![root_path.to_string_lossy().to_string()],
            default_tag_ids: Vec::new(),
        })
        .await
        .unwrap();

    runtime
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            name: "Blackhole".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: blackhole_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            options: Default::default(),
            tag_ids: Vec::new(),
        })
        .await
        .unwrap();

    // Configure mock Torznab indexer returning distinct 1080p Bluray hits per movie tmdbid
    let mock = MockServer::start().await;
    for (tmdb_id, title, hash) in [
        (
            "8000",
            "Movie.One.2024.1080p.BluRay.x264-GRP",
            "0123456789abcdef0123456789abcdef01234567",
        ),
        (
            "8001",
            "Movie.Two.2024.1080p.BluRay.x264-GRP",
            "abcdef0123456789abcdef0123456789abcdef01",
        ),
    ] {
        let rss_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
  <channel>
    <item>
      <title>{title}</title>
      <guid>guid-{tmdb_id}</guid>
      <pubDate>Mon, 01 Jan 2024 00:00:00 +0000</pubDate>
      <link>magnet:?xt=urn:btih:{hash}</link>
      <size>8000000000</size>
      <torznab:attr name="seeders" value="50"/>
    </item>
  </channel>
</rss>"#
        );
        Mock::given(method("GET"))
            .and(path("/api"))
            .and(wiremock::matchers::query_param("tmdbid", tmdb_id))
            .respond_with(ResponseTemplate::new(200).set_body_string(rss_xml))
            .mount(&mock)
            .await;
    }

    runtime
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "MockTorznab".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: mock.uri(),
            api_key: Some(secrecy::SecretString::from("k".to_string())),
            api_path: Some("/api".to_string()),
            additional_params: None,
            categories: vec![2000],
            enable_rss: true,
            enable_automatic_search: true,
            enable_interactive_search: true,
            priority: 1,
            minimum_seeders: 1,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: marquee_domain::FreeleechMode::None,
            download_client_id: None,
            rate_limit_per_min: 60,
            retention_days: None,
            skip_stalled_strikes: false,
            use_proxy: false,
            allow_insecure_tls: false,
            enabled: true,
            tag_ids: Vec::new(),
        })
        .await
        .unwrap();

    // Create 3 movie targets: m1 (released), m2 (released), m3 (pre-air future digital release)
    let yesterday = (Utc::now() - Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let next_year = (Utc::now() + Duration::days(365))
        .format("%Y-%m-%d")
        .to_string();

    let mut target_ids = Vec::new();
    for (idx, (title, rel_date)) in [
        ("Movie One", &yesterday),
        ("Movie Two", &yesterday),
        ("Future PreAir Movie", &next_year),
    ]
    .into_iter()
    .enumerate()
    {
        let item = runtime
            .catalog
            .upsert_movie(UpsertMovieInput {
                title: title.to_string(),
                year: Some(2024),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(110),
                content_rating: None,
                original_language: Some("en".to_string()),
                collection_id: None,
                in_cinemas_date: Some(rel_date.clone()),
                digital_release_date: Some(rel_date.clone()),
                physical_release_date: None,
                external_ids: vec![(
                    marquee_domain::ExternalIdProvider::TmdbMovie,
                    format!("{}", 8000 + idx),
                )],
                aliases: Vec::new(),
                genres: Vec::new(),
                synced_now: false,
            })
            .await
            .unwrap();
        let target = runtime
            .targets
            .create_target(CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib.id,
                root_folder_id: lib.root_folders[0].id,
                label: "Default".to_string(),
                folder_path: format!("{title} (2024)"),
                quality_profile_id: Some(prof.id),
                monitored: true,
                monitor_preset: MonitorPreset::All,
                monitor_new_items: marquee_domain::MonitorNewItems::All,
                edition: None,
                preferred_language: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders: false,
                source_kind: SourceKind::Manual,
                tag_ids: Vec::new(),
                inherit_library_defaults: false,
                inherit_library_default_tags: None,
            })
            .await
            .unwrap();
        target_ids.push(target.summary.id);
    }

    // 0. Default max_concurrent_downloads is 0 (unlimited), and bulk search pace derives from indexer RPM.
    assert_eq!(AutomationSettings::default().max_concurrent_downloads, 0);
    let pace = runtime.acquisition.recommended_bulk_search_pace().await;
    assert_eq!(pace, std::time::Duration::from_millis(1_000));

    // 1. Set max_concurrent_downloads = 1, sweep_batch_size = 1, sweep_cooldown_hours = 24,
    //    broadcast_pre_air_guard_enabled = true.
    runtime
        .settings
        .update_automation(AutomationSettings {
            max_concurrent_downloads: 1,
            sweep_batch_size: 1,
            sweep_cooldown_hours: 24,
            max_auto_grabs_per_hour: 10,
            broadcast_pre_air_guard_enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // First sweep: capped at sweep_batch_size = 1 (even though caller asks for 25), grabs Movie One!
    let s1 = runtime
        .acquisition
        .missing_upgrade_sweep(25, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s1.targets_checked, 1, "s1={s1:?}");
    assert_eq!(s1.grabs_triggered, 1, "s1={s1:?}");

    // 2. With 1 active download (Movie One is Queued) and max_concurrent_downloads = 1,
    //    an automatic grab (bypass_delay = false) for Movie Two must be rejected with Conflict!
    let auto_cap_err = runtime
        .acquisition
        .grab_release(GrabReleaseRequest {
            version_target_id: target_ids[1],
            episode_ids: Vec::new(),
            release_title: "Movie.Two.2024.1080p.BluRay.x264-GRP".to_string(),
            download_url: "magnet:?xt=urn:btih:1111111111111111111111111111111111111111"
                .to_string(),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: Some("Mock".to_string()),
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: None,
            size_bytes: Some(2_000_000_000),
            published_at: None,
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap_err();
    assert!(
        matches!(auto_cap_err, marquee_core::CoreError::Conflict(_)),
        "expected Conflict when max_concurrent_downloads reached, got {auto_cap_err:?}"
    );

    // 3. Raise max_concurrent_downloads = 5, set sweep_batch_size = 10, max_auto_grabs_per_hour = 1 ->
    //    since 1 grab already occurred in the last hour, sweep stops immediately!
    runtime
        .settings
        .update_automation(AutomationSettings {
            max_concurrent_downloads: 5,
            sweep_batch_size: 10,
            sweep_cooldown_hours: 24,
            max_auto_grabs_per_hour: 1,
            broadcast_pre_air_guard_enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let s_hourly = runtime
        .acquisition
        .missing_upgrade_sweep(10, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(s_hourly.targets_checked, 0);
    assert_eq!(s_hourly.searches_run, 0);

    // 4. Set max_concurrent_downloads = 0 (unlimited) and max_auto_grabs_per_hour = 10:
    //    Movie One is in 24h cooldown, Movie Two is searched & grabbed with no concurrency cap,
    //    and Future PreAir Movie is skipped by broadcast_pre_air_guard_enabled (never searched)!
    runtime
        .settings
        .update_automation(AutomationSettings {
            max_concurrent_downloads: 0,
            sweep_batch_size: 10,
            sweep_cooldown_hours: 24,
            max_auto_grabs_per_hour: 10,
            broadcast_pre_air_guard_enabled: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let s2 = runtime
        .acquisition
        .missing_upgrade_sweep(10, CancellationToken::new())
        .await
        .unwrap();
    // Movie One skipped by cooldown; Future PreAir Movie skipped before consuming a batch slot
    // or searching -> only Movie Two is checked/searched/grabbed!
    assert_eq!(s2.targets_checked, 1);
    assert_eq!(s2.searches_run, 1);
    assert_eq!(s2.grabs_triggered, 1);
}

#[tokio::test]
async fn bulk_search_endpoint_enqueues_target_search_job_and_validates_input() {
    let (_dir, runtime, app, _admin, api_key) =
        boot_admin_env("bulk_search_endpoint.sqlite", ProxyConfig::default()).await;

    // Empty target_ids rejected with 400
    let (status, _) = send_json(
        &app,
        Method::POST,
        "/api/v1/indexers/search-bulk",
        Some(&api_key),
        Some(json!({ "target_ids": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Valid target_ids deduplicated and enqueued as JOB_TARGET_SEARCH (202 Accepted)
    let (status, body) = send_json(
        &app,
        Method::POST,
        "/api/v1/indexers/search-bulk",
        Some(&api_key),
        Some(json!({ "target_ids": [101, 202, 101] })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["kind"], marquee_core::JOB_TARGET_SEARCH);
    let job_id: i64 = body["job_id"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| body["job_id"].as_i64())
        .expect("numeric job_id");
    let job = runtime
        .jobs
        .get(marquee_domain::JobId::new(job_id))
        .await
        .expect("load job");
    assert_eq!(job.kind, marquee_core::JOB_TARGET_SEARCH);
    assert_eq!(job.payload["version_target_ids"], json!([101, 202]));
}

#[tokio::test]
async fn bulk_edit_endpoint_updates_quality_profile_and_persists_before_bulk_search() {
    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("bulk_edit_profile.sqlite", ProxyConfig::default()).await;

    let movies_dir = dir.path().join("movies");
    std::fs::create_dir_all(&movies_dir).unwrap();
    let lib = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: marquee_domain::MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let profiles = runtime.quality.list_profiles().await.unwrap();
    let movie_profiles: Vec<_> = profiles
        .iter()
        .filter(|p| p.media_type == marquee_domain::VirtualMediaType::Movie)
        .collect();
    assert!(
        movie_profiles.len() >= 2,
        "expected at least 2 seeded movie profiles"
    );
    let initial_profile_id = movie_profiles[0].id;
    let next_profile_id = movie_profiles[1].id;

    let item = runtime
        .catalog
        .upsert_movie(marquee_core::UpsertMovieInput {
            title: "Blade Runner 2049".to_string(),
            year: Some(2017),
            overview: None,
            status: None,
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(164),
            content_rating: None,
            original_language: Some("en".to_string()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    let target = runtime
        .targets
        .create_target(marquee_core::CreateVersionTargetInput {
            media_item_id: item.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Blade Runner 2049 (2017)".to_string(),
            quality_profile_id: Some(initial_profile_id),
            monitored: true,
            monitor_preset: marquee_domain::MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: marquee_domain::MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    // Send exact JSON shape that MassEditModal.vue sends (string IDs)
    let (status, body) = send_json(
        &app,
        Method::POST,
        "/api/v1/targets/bulk-edit",
        Some(&api_key),
        Some(json!({
            "target_ids": [target.summary.id.to_string()],
            "quality_profile_id": next_profile_id.to_string(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bulk-edit failed: {body}");
    assert_eq!(
        body[0]["quality_profile_id"].as_str(),
        Some(next_profile_id.to_string().as_str())
    );

    // Re-read from DB via GET /api/v1/targets/{id}
    let (get_status, get_body) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/targets/{}", target.summary.id),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(get_status, StatusCode::OK);
    assert_eq!(
        get_body["summary"]["quality_profile_id"].as_str(),
        Some(next_profile_id.to_string().as_str())
    );

    // Clear profile with explicit null
    let (clear_status, clear_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/targets/bulk-edit",
        Some(&api_key),
        Some(json!({
            "target_ids": [target.summary.id.to_string()],
            "quality_profile_id": null,
        })),
    )
    .await;
    assert_eq!(clear_status, StatusCode::OK);
    assert!(clear_body[0]["quality_profile_id"].is_null());

    // Context-aware mixed bulk edit: TV series receives monitor_preset/monitor_new_items/
    // use_season_folders (and ignores minimum_availability); movie receives minimum_availability
    // (and ignores episodic fields).
    let tv_dir = dir.path().join("tv");
    std::fs::create_dir_all(&tv_dir).unwrap();
    let tv_lib = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "TV Shows".to_string(),
            media_type: marquee_domain::MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: true,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_dir.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let series_item = runtime
        .catalog
        .upsert_series(marquee_core::UpsertSeriesInput {
            media_type: marquee_domain::MediaType::Series,
            title: "Severance".to_string(),
            year: Some(2022),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(50),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: marquee_domain::SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: marquee_domain::EpisodeOrdering::TvdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![],
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await
        .unwrap();
    runtime
        .catalog
        .sync_seasons_and_episodes(
            series_item.id,
            vec![marquee_core::UpsertSeasonInput {
                season_number: 1,
                name: Some("Season 1".to_string()),
                overview: None,
                poster_url: None,
                air_date: Some("2022-02-18".to_string()),
                episodes: vec![
                    marquee_core::UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Past Ep".to_string()),
                        overview: None,
                        air_date: Some("2022-02-18".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                    marquee_core::UpsertEpisodeInput {
                        episode_number: 2,
                        tvdb_id: None,
                        absolute_number: Some(2),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Future Ep".to_string()),
                        overview: None,
                        air_date: Some("2099-05-01".to_string()),
                        air_timestamp: None,
                        runtime_mins: Some(50),
                    },
                ],
            }],
            Some(&runtime.quality),
        )
        .await
        .unwrap();
    let tv_target = runtime
        .targets
        .create_target(marquee_core::CreateVersionTargetInput {
            media_item_id: series_item.id,
            library_id: tv_lib.id,
            root_folder_id: tv_lib.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: "Severance (2022)".to_string(),
            quality_profile_id: None,
            monitored: false,
            monitor_preset: marquee_domain::MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: marquee_domain::MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let (mix_status, mix_body) = send_json(
        &app,
        Method::POST,
        "/api/v1/targets/bulk-edit",
        Some(&api_key),
        Some(json!({
            "target_ids": [target.summary.id.to_string(), tv_target.summary.id.to_string()],
            "minimum_availability": "announced",
            "monitor_preset": "future",
            "monitor_new_items": "none",
            "use_season_folders": false,
        })),
    )
    .await;
    assert_eq!(mix_status, StatusCode::OK, "mixed bulk-edit failed: {mix_body}");

    let (_, movie_after) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/targets/{}", target.summary.id),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(movie_after["summary"]["minimum_availability"], "announced");
    assert_eq!(movie_after["summary"]["monitor_preset"], "all");
    assert_eq!(movie_after["summary"]["monitor_new_items"], "all");

    let (_, tv_after) = send_json(
        &app,
        Method::GET,
        &format!("/api/v1/targets/{}", tv_target.summary.id),
        Some(&api_key),
        None,
    )
    .await;
    assert_eq!(tv_after["summary"]["minimum_availability"], "released");
    assert_eq!(tv_after["summary"]["monitored"], true);
    assert_eq!(tv_after["summary"]["monitor_preset"], "future");
    assert_eq!(tv_after["summary"]["monitor_new_items"], "none");
    assert_eq!(tv_after["summary"]["use_season_folders"], false);
    assert_eq!(tv_after["summary"]["monitored_episode_count"], 1);
    let eps = tv_after["episodes"].as_array().unwrap();
    let ep1 = eps.iter().find(|e| e["episode_number"] == 1).unwrap();
    let ep2 = eps.iter().find(|e| e["episode_number"] == 2).unwrap();
    assert_eq!(ep1["monitored"], false);
    assert_eq!(ep2["monitored"], true);
}
