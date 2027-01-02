use axum::http::{Method, StatusCode};
use serde_json::json;

use marquee_core::{ROLE_REQUESTER, ROLE_VIEWER};

use crate::common::{boot_test_env, send_with_raw as send};

fn json_id(val: &serde_json::Value) -> i64 {
    val.as_i64()
        .or_else(|| val.as_str().and_then(|s| s.parse::<i64>().ok()))
        .unwrap_or_else(|| panic!("expected integer or numeric-string ID, got {val:?}"))
}

#[tokio::test]
async fn requests_and_watchlist_http_rbac_csrf_quotas_and_discover_shelf() {
    let (dir, rt, app) = boot_test_env("requests_http.sqlite").await;

    // 1. Setup Admin
    let (status, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 2. Discover built-in Requester and Viewer role IDs via /api/v1/iam/roles/request-policies
    let (st, _, _, policies) = send(
        &app,
        Method::GET,
        "/api/v1/iam/roles/request-policies",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let role_list = policies.as_array().expect("roles array");
    let requester_role_id = json_id(
        &role_list
            .iter()
            .find(|r| r["role_name"] == ROLE_REQUESTER)
            .expect("Requester role present")["role_id"],
    );
    let viewer_role_id = json_id(
        &role_list
            .iter()
            .find(|r| r["role_name"] == ROLE_VIEWER)
            .expect("Viewer role present")["role_id"],
    );

    // 3. Create Requester (alice) and Viewer (bob) users
    let (st, _, _, alice_created) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "alice",
            "password": "AlicePassword123!",
            "role_ids": [requester_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let alice_id = alice_created["id"].as_str().expect("alice id").to_string();

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "bob",
            "password": "BobPassword123!",
            "role_ids": [viewer_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, alice_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "alice", "password": "AlicePassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let alice_cookie = alice_cookie.unwrap();
    let alice_hdrs = [
        ("Cookie", alice_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let (st, bob_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "bob", "password": "BobPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bob_cookie = bob_cookie.unwrap();
    let bob_hdrs = [
        ("Cookie", bob_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // 4. Create movie profiles (1080p and 4K) + library with root folder
    let (st, _, _, p_1080) = send(
        &app,
        Method::POST,
        "/api/v1/quality/profiles",
        &admin_hdrs,
        Some(json!({
            "name": "HTTP 1080p",
            "media_type": "movie",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-1080p",
            "min_format_score": 0,
            "cutoff_format_score": 0,
            "min_upgrade_increment": 1,
            "qualities": [
                { "name": "Bluray-1080p", "allowed": true },
                { "name": "WEBDL-1080p", "allowed": true }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let p_1080_id = json_id(&p_1080["id"]);

    let (st, _, _, p_4k) = send(
        &app,
        Method::POST,
        "/api/v1/quality/profiles",
        &admin_hdrs,
        Some(json!({
            "name": "HTTP 4K",
            "media_type": "movie",
            "mode": "advanced",
            "upgrade_allowed": true,
            "cutoff_quality": "Bluray-2160p",
            "min_format_score": 0,
            "cutoff_format_score": 0,
            "min_upgrade_increment": 1,
            "qualities": [
                { "name": "Bluray-2160p", "allowed": true }
            ]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let p_4k_id = json_id(&p_4k["id"]);

    let movie_root = dir.path().join("http_movies");
    std::fs::create_dir_all(&movie_root).unwrap();
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/libraries",
        &admin_hdrs,
        Some(json!({
            "name": "Movies",
            "media_type": "movie",
            "default_quality_profile_id": p_1080_id,
            "root_folders": [movie_root.to_string_lossy()]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 5. Configure global request settings (movie_limit = 1 / 7d) and Requester role policy (1080p manual)
    let (st, _, _, settings_res) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/requests",
        &admin_hdrs,
        Some(json!({
            "enabled": true,
            "movie_limit": 1,
            "movie_window_days": 7,
            "tv_limit": 2,
            "tv_window_days": 7,
            "tv_quota_mode": "season"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(settings_res["movie_limit"], 1);
    assert_eq!(settings_res["tv_quota_mode"], "season");

    let (st, _, _, role_pol) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/iam/roles/{requester_role_id}/request-policy"),
        &admin_hdrs,
        Some(json!({
            "profile_grants": [
                {
                    "media_type": "movie",
                    "quality_profile_id": p_1080_id,
                    "auto_approve": false
                }
            ],
            "quota": {}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(role_pol["profile_grants"].as_array().unwrap().len(), 1);

    // 6. CSRF enforcement: cookie-auth POST without X-Requested-With must be 403
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/watchlist",
        &[("Cookie", alice_cookie.as_str())],
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 603,
            "title": "The Matrix"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 7. RBAC enforcement:
    // - Viewer (bob) cannot access /requests or /settings/requests
    for (method, path) in [
        (Method::GET, "/api/v1/requests"),
        (Method::GET, "/api/v1/requests/summary"),
        (Method::GET, "/api/v1/requests/quota"),
        (Method::GET, "/api/v1/settings/requests"),
        (Method::GET, "/api/v1/iam/roles/request-policies"),
    ] {
        let (st, _, _, _) = send(&app, method, path, &bob_hdrs, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "Viewer must be forbidden on {path}");
    }
    // - Viewer CAN use Watchlist (has library.view)
    let (st, _, _, _) = send(&app, Method::GET, "/api/v1/watchlist", &bob_hdrs, None).await;
    assert_eq!(st, StatusCode::OK);

    // - Requester (alice) cannot access admin settings or policies
    for path in [
        "/api/v1/settings/requests",
        "/api/v1/iam/roles/request-policies",
        "/api/v1/iam/users/request-policies",
    ] {
        let (st, _, _, _) = send(&app, Method::GET, path, &alice_hdrs, None).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "Requester must be forbidden on {path}"
        );
    }

    // 8. Requester checks request options & submits request
    let (st, _, _, opts) = send(
        &app,
        Method::GET,
        "/api/v1/requests/options?media_type=movie&tmdb_id=603",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(opts["profiles"].as_array().unwrap().len(), 1);
    assert_eq!(json_id(&opts["profiles"][0]["quality_profile_id"]), p_1080_id);
    assert_eq!(opts["quota"]["movie"]["limit"], 1);

    // Requesting ungranted 4K profile -> 403 Forbidden
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/requests",
        &alice_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 603,
            "title": "The Matrix",
            "year": 1999,
            "quality_profile_id": p_4k_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Requesting granted 1080p profile -> 201 Created (pending)
    let (st, _, _, created) = send(
        &app,
        Method::POST,
        "/api/v1/requests",
        &alice_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 603,
            "title": "The Matrix",
            "year": 1999,
            "quality_profile_id": p_1080_id,
            "note": "Classic!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let req_id = json_id(&created["id"]);
    assert_eq!(created["status"], "pending");

    // 2nd movie request exceeds quota (1/1) -> 429 Too Many Requests
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/requests",
        &alice_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 155,
            "title": "The Dark Knight",
            "year": 2008,
            "quality_profile_id": p_1080_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

    // 9. Watchlist + Discover "watchlist" shelf hydration
    let (st, _, _, wl_added) = send(
        &app,
        Method::POST,
        "/api/v1/watchlist",
        &alice_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 603,
            "title": "The Matrix",
            "year": 1999
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert_eq!(wl_added["request_status"], "pending");

    let (st, _, _, shelf) = send(
        &app,
        Method::GET,
        "/api/v1/discover/shelves?shelf=watchlist&page=1",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let shelf_items = shelf.as_array().unwrap();
    assert_eq!(shelf_items.len(), 1);
    assert_eq!(shelf_items[0]["tmdb_id"], 603);
    assert_eq!(shelf_items[0]["in_watchlist"], true);
    assert_eq!(shelf_items[0]["request_status"], "pending");

    // Bob's watchlist shelf is isolated (empty)
    let (st, _, _, bob_shelf) = send(
        &app,
        Method::GET,
        "/api/v1/discover/shelves?shelf=watchlist&page=1",
        &bob_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(bob_shelf.as_array().unwrap().is_empty());

    // 10. Account request preferences
    let (st, _, _, prefs) = send(
        &app,
        Method::PUT,
        "/api/v1/account/request-preferences",
        &alice_hdrs,
        Some(json!({ "plex_auto_request_movies": true })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prefs["plex_auto_request_movies"], true);
    assert_eq!(prefs["plex_auto_request_tv"], false);

    // 11. Requester cannot approve own request; Admin summary & approve works
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/requests/{req_id}/approve"),
        &alice_hdrs,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, summary) = send(
        &app,
        Method::GET,
        "/api/v1/requests/summary",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(summary["pending"], 1);
    assert_eq!(summary["my_pending"], 0);

    let (st, _, _, approved) = send(
        &app,
        Method::POST,
        &format!("/api/v1/requests/{req_id}/approve"),
        &admin_hdrs,
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(approved["status"], "processing");
    assert!(json_id(&approved["version_target_id"]) > 0);

    // 12. Requester cannot cancel a non-pending request (409), Admin can delete it (204)
    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/requests/{req_id}"),
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/requests/{req_id}"),
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // 13. Remove watchlist bookmark -> 204 No Content
    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        "/api/v1/watchlist/movie/603",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // 14. Phase 4 Plex Account status & manual watchlist sync
    let (st, _, _, plex_status) = send(
        &app,
        Method::GET,
        "/api/v1/account/plex",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(plex_status["linked"], false);
    assert_eq!(plex_status["has_token"], false);

    // Watchlist sync fails with 400 when user has no linked Plex token, and enforces CSRF.
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/watchlist/sync",
        &[("Cookie", alice_cookie.as_str())],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/watchlist/sync",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // Seed an encrypted Plex identity token for Alice and verify POST /api/v1/watchlist/sync -> 202 Accepted.
    let now = chrono::Utc::now().fixed_offset();
    let alice_uid_str = alice_id.clone();
    let secret_key = rt.secret_key.clone();
    rt.db
        .write_tx(|tx| {
            let alice_uid_str = alice_uid_str.clone();
            let secret_key = secret_key.clone();
            Box::pin(async move {
                use marquee_db::entities::user_identities;
                use marquee_db::migration::sea_orm::{ActiveModelTrait, DbErr, Set};
                let inserted = user_identities::ActiveModel {
                    user_id: Set(alice_uid_str),
                    provider: Set("plex".to_string()),
                    provider_subject: Set("plex-http-999".to_string()),
                    metadata_json: Set(Some(r#"{"username":"alice_plex"}"#.to_string())),
                    access_token_enc: Set(None),
                    token_updated_at: Set(None),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let aad = marquee_core::plex_identity_token_aad(inserted.id);
                let enc = secret_key
                    .encrypt_with_aad("fake-plex-token", aad.as_bytes())
                    .unwrap();
                let mut active: user_identities::ActiveModel = inserted.into();
                active.access_token_enc = Set(Some(enc));
                active.token_updated_at = Set(Some(now));
                active.update(tx).await?;
                Ok::<_, DbErr>(())
            })
        })
        .await
        .unwrap();

    let (st, _, _, plex_linked) = send(
        &app,
        Method::GET,
        "/api/v1/account/plex",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(plex_linked["linked"], true);
    assert_eq!(plex_linked["has_token"], true);
    assert_eq!(plex_linked["plex_username"], "alice_plex");

    let (st, _, _, queued) = send(
        &app,
        Method::POST,
        "/api/v1/watchlist/sync",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);
    assert_eq!(queued["kind"], marquee_core::JOB_PLEX_WATCHLIST_SYNC);
    assert!(json_id(&queued["job_id"]) > 0);

    // DELETE /api/v1/account/plex unlinks Alice's Plex account -> 204 No Content.
    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        "/api/v1/account/plex",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    let (st, _, _, after_unlink) = send(
        &app,
        Method::GET,
        "/api/v1/account/plex",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(after_unlink["linked"], false);

    // 15. Phase 5 Shareable Invite Links: admin create, public preview, CSRF guard, local accept, revoke
    let (st, _, _, inv) = send(
        &app,
        Method::POST,
        "/api/v1/invites",
        &admin_hdrs,
        Some(json!({
            "label": "HTTP Test Invite",
            "allow_local": true,
            "allow_plex": false,
            "max_uses": 1,
            "expires_in_hours": 24
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let inv_id = json_id(&inv["id"]);
    let inv_code = inv["code"].as_str().expect("invite code").to_string();
    assert_eq!(inv["status"], "active");
    assert_eq!(inv["role_name"], ROLE_REQUESTER);

    // Requester cannot list/create invites -> 403
    let (st, _, _, _) = send(&app, Method::GET, "/api/v1/invites", &alice_hdrs, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Public preview succeeds without auth cookie
    let (st, _, _, preview) = send(
        &app,
        Method::GET,
        &format!("/api/v1/auth/invites/{inv_code}"),
        &[],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview["valid"], true);
    assert_eq!(preview["allow_local"], true);
    assert_eq!(preview["allow_plex"], false);

    // Accept without CSRF header -> 403
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/auth/invites/{inv_code}/accept-local"),
        &[],
        Some(json!({
            "username": "invited_charlie",
            "password": "CharliePassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Accept with CSRF header -> 201 + session cookie
    let (st, charlie_cookie, _, charlie_principal) = send(
        &app,
        Method::POST,
        &format!("/api/v1/auth/invites/{inv_code}/accept-local"),
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "invited_charlie",
            "password": "CharliePassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    assert!(charlie_cookie.is_some());
    assert_eq!(charlie_principal["username"], "invited_charlie");

    // Second accept on exhausted invite -> 409 Conflict
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/auth/invites/{inv_code}/accept-local"),
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "invited_dave",
            "password": "DavePassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Admin revokes invite -> 204
    let (st, _, _, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/invites/{inv_id}"),
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Account Plex linking mutations must reject API keys (403 Forbidden) to prevent
    // scoped/read-only API key privilege escalation via Plex account binding.
    let (st, _, _, key_res) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &admin_hdrs,
        Some(json!({
            "name": "Read-Only Widget Key",
            "scopes": ["library.view"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let scoped_api_key = key_res["raw_key"].as_str().expect("scoped api key").to_string();
    let api_key_hdrs = [
        ("X-Api-Key", scoped_api_key.as_str()),
        ("X-Requested-With", "Marquee"),
    ];
    for (method, path, body) in [
        (Method::POST, "/api/v1/account/plex/start", None),
        (
            Method::POST,
            "/api/v1/account/plex/poll",
            Some(json!({ "pin_id": 12345 })),
        ),
        (Method::DELETE, "/api/v1/account/plex", None),
    ] {
        let (st, _, _, _) = send(&app, method.clone(), path, &api_key_hdrs, body).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "API key must be forbidden on {method} {path}"
        );
    }
}

#[tokio::test]
async fn trakt_import_list_oauth_http_routes_to_unified_relay_pkce_flow() {
    use std::sync::Arc;
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let relay = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/trakt/device/code"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "error": "provider_not_configured"
        })))
        .expect(0)
        .mount(&relay)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/trakt/start"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "state": "pkce-state-1",
            "poll_secret": "pkce-secret-1",
            "authorize_url": "https://trakt.tv/oauth/authorize?client_id=relay-cid&state=pkce-state-1",
            "expires_in": 300,
            "interval": 3
        })))
        .expect(1)
        .mount(&relay)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/trakt/poll"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "authorized",
            "access_token": "trakt-pkce-access",
            "refresh_token": "trakt-pkce-refresh",
            "expires_in": 86400,
            "created_at": chrono::Utc::now().timestamp(),
            "client_id": "relay-public-client-id"
        })))
        .expect(1)
        .mount(&relay)
        .await;

    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("trakt_pkce_http.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = marquee_core::connect_migrate_and_bootstrap(&url)
        .await
        .expect("connect");
    let key = Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data dir");
    let rt = Arc::new(marquee_core::AppRuntime::with_options_and_relay(
        db,
        key.clone(),
        key.source,
        marquee_integrations::HttpClientFactory::new_default(),
        data_dir,
        Some(relay.uri()),
    ));
    let app = marquee_server::build_router(rt.clone(), marquee_server::ProxyConfig::default());

    let (status, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Verify CSRF guard enforces X-Requested-With on all provider OAuth start routes, even if an API key header is sent.
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists/providers/tmdb/oauth/start",
        &[("Cookie", admin_cookie.as_str()), ("X-Api-Key", "mqk_forged")],
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // POST /api/v1/import-lists/providers/trakt/oauth/start must hit the unified PKCE handler (never legacy device/code).
    let (st, _, raw, started) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists/providers/trakt/oauth/start",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "expected 200 OK, got {st}: {raw}");
    assert_eq!(started["flow_type"], "browser_redirect");
    assert_eq!(
        started["authorize_url"],
        "https://trakt.tv/oauth/authorize?client_id=relay-cid&state=pkce-state-1"
    );
    let poll_id = started["poll_id"].as_str().expect("poll_id");

    let (st, _, raw, polled) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists/providers/trakt/oauth/poll",
        &admin_hdrs,
        Some(json!({ "poll_id": poll_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "expected 200 OK, got {st}: {raw}");
    assert_eq!(polled["status"], "authorized");
    assert!(polled["grant_id"].as_str().is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn account_lists_and_multi_user_sharing_http_security_and_visibility() {
    let (_dir, rt, app) = boot_test_env("account_lists_http.sqlite").await;

    let (status, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let (admin_principal, _) = rt
        .auth
        .login_local("admin", "AdminPassword123!", None, None)
        .await
        .expect("admin login");
    let (_, admin_api_key) = rt
        .auth
        .create_api_key(admin_principal.user_id, "Test Admin Key", None)
        .await
        .expect("create api key");
    let api_hdrs = [("X-Api-Key", admin_api_key.as_str())];

    // Fetch built-in Requester and Viewer role IDs.
    let (st, _, _, policies) = send(
        &app,
        Method::GET,
        "/api/v1/iam/roles/request-policies",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let role_list = policies.as_array().expect("roles array");
    let requester_role_id = json_id(
        &role_list
            .iter()
            .find(|r| r["role_name"] == ROLE_REQUESTER)
            .expect("Requester role")["role_id"],
    );
    let viewer_role_id = json_id(
        &role_list
            .iter()
            .find(|r| r["role_name"] == ROLE_VIEWER)
            .expect("Viewer role")["role_id"],
    );

    // Create alice (Requester) and bob (Viewer).
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "alice",
            "password": "AlicePassword123!",
            "role_ids": [requester_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "bob",
            "password": "BobPassword123!",
            "role_ids": [viewer_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    let (st, alice_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "alice", "password": "AlicePassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let alice_cookie = alice_cookie.unwrap();
    let alice_hdrs = [
        ("Cookie", alice_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let (st, bob_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "bob", "password": "BobPassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let bob_cookie = bob_cookie.unwrap();
    let bob_hdrs = [
        ("Cookie", bob_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Admin creates a global import list (private by default).
    let (st, _, raw, global) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists",
        &admin_hdrs,
        Some(json!({
            "name": "Server Picks",
            "provider": "tmdb",
            "enabled": true,
            "action": "browse_only",
            "media_filter": "all",
            "config": { "list_kind": "list", "list_id": 777, "limit": 20 },
            "show_on_discover": true,
            "discover_sort_order": 5,
            "shared_with_users": false,
            "monitored": false,
            "search_on_add": false,
            "max_items_per_sync": 50,
            "sync_interval_minutes": 60,
            "tag_ids": []
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create global failed: {raw}");
    let global_id = json_id(&global["id"]);

    // API key must be rejected on interactive-session-only endpoints.
    for (method, path, body) in [
        (Method::GET, "/api/v1/account/lists".to_string(), None),
        (
            Method::POST,
            "/api/v1/account/lists".to_string(),
            Some(json!({
                "name": "Key List",
                "provider": "tmdb",
                "enabled": true,
                "action": "browse_only",
                "media_filter": "all",
                "config": { "list_kind": "list", "list_id": 111, "limit": 20 },
                "show_on_discover": true,
                "discover_sort_order": 1,
                "max_items_per_sync": 20,
                "sync_interval_minutes": 60
            })),
        ),
        (
            Method::PUT,
            format!("/api/v1/account/lists/shared/{global_id}/visibility"),
            Some(json!({ "hidden": true })),
        ),
        (
            Method::POST,
            "/api/v1/import-lists/multi-user-sharing".to_string(),
            Some(json!({ "mode": "share_all" })),
        ),
    ] {
        let (st, _, raw, _) = send(&app, method.clone(), &path, &api_hdrs, body).await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "expected API key 403 for {method} {path}, got {st}: {raw}"
        );
    }

    // Admin shares global lists via interactive session.
    let (st, _, raw, shared_status) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists/multi-user-sharing",
        &admin_hdrs,
        Some(json!({ "mode": "share_all" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "share_all failed: {raw}");
    assert_eq!(shared_status["show_banner"], false);

    // Viewer (no lists.personal) can GET /account/lists and hide shared global list, but cannot POST /account/lists.
    let (st, _, raw, overview) = send(
        &app,
        Method::GET,
        "/api/v1/account/lists",
        &bob_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "viewer GET account lists failed: {raw}");
    assert_eq!(overview["personal_lists_enabled"], false);

    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/account/lists",
        &bob_hdrs,
        Some(json!({
            "name": "Viewer List",
            "provider": "tmdb",
            "enabled": true,
            "action": "browse_only",
            "media_filter": "all",
            "config": { "list_kind": "list", "list_id": 222, "limit": 20 },
            "show_on_discover": true,
            "discover_sort_order": 1,
            "max_items_per_sync": 20,
            "sync_interval_minutes": 60
        })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/account/lists/shared/{global_id}/visibility"),
        &bob_hdrs,
        Some(json!({ "hidden": true })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "viewer hide failed: {raw}");

    let (st, _, _, _) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/shelves?shelf=list:{global_id}&page=1"),
        &bob_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Requester (alice) creates, updates, views on Discover, and deletes a personal list; bob gets 404 on Discover.
    let (st, _, raw, created) = send(
        &app,
        Method::POST,
        "/api/v1/account/lists",
        &alice_hdrs,
        Some(json!({
            "name": "Alice Shelf",
            "provider": "tmdb",
            "enabled": true,
            "action": "browse_only",
            "media_filter": "all",
            "config": { "list_kind": "list", "list_id": 333, "limit": 20 },
            "show_on_discover": true,
            "discover_sort_order": 1,
            "max_items_per_sync": 25,
            "sync_interval_minutes": 60
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "alice create failed: {raw}");
    let alice_list_id = json_id(&created["id"]);

    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/account/lists/{alice_list_id}"),
        &alice_hdrs,
        Some(json!({
            "name": "Alice Shelf Updated",
            "enabled": true,
            "action": "browse_only",
            "media_filter": "all",
            "config": { "list_kind": "list", "list_id": 333, "limit": 20 },
            "show_on_discover": true,
            "discover_sort_order": 1,
            "max_items_per_sync": 25,
            "sync_interval_minutes": 60
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "alice update failed: {raw}");

    let (st, _, raw, alice_catalog) = send(
        &app,
        Method::GET,
        "/api/v1/discover/shelves/catalog",
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "alice catalog failed: {raw}");
    assert!(
        alice_catalog
            .as_array()
            .unwrap()
            .iter()
            .any(|s| {
                s.get("import_list_id")
                    .filter(|v| !v.is_null())
                    .map(json_id)
                    == Some(alice_list_id)
                    && s["owner_scope"] == "personal"
            })
    );

    let (st, _, _, _) = send(
        &app,
        Method::GET,
        &format!("/api/v1/discover/shelves?shelf=list:{alice_list_id}&page=1"),
        &bob_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, _, raw, _) = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/account/lists/{alice_list_id}"),
        &alice_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "alice delete failed: {raw}");

    // [M-7] RequireSystemSettings runs before Path(id), so malformed IDs return 403 (not 400).
    for method in [Method::GET, Method::DELETE] {
        let (st, _, raw, _) = send(
            &app,
            method.clone(),
            "/api/v1/import-lists/not-an-int",
            &bob_hdrs,
            None,
        )
        .await;
        assert_eq!(
            st,
            StatusCode::FORBIDDEN,
            "{method} malformed ID must return 403 before path parse: {raw}"
        );
    }
    let (st, _, raw, _) = send(
        &app,
        Method::POST,
        "/api/v1/import-lists/not-an-int/sync",
        &bob_hdrs,
        None,
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "POST sync malformed ID must return 403 before path parse: {raw}"
    );

    // [M-8] JsonObject rejects positional JSON arrays with structured 400 ErrorEnvelope.
    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/account/lists/shared/{global_id}/visibility"),
        &bob_hdrs,
        Some(json!([true])),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "JsonObject must reject array body with 400: {raw}"
    );

    // [C-1] Personal list test/create rejects custom_json & custom_rss over HTTP.
    let (st, _, raw, _) = send(
        &app,
        Method::POST,
        "/api/v1/account/lists/test",
        &alice_hdrs,
        Some(json!({
            "provider": "custom_json",
            "config": { "url": "http://127.0.0.1:8080/internal", "limit": 10 }
        })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::BAD_REQUEST,
        "personal custom_json test must be rejected with 400: {raw}"
    );

    // [Wave 6B] PUT /api/v1/settings/requests rejects Admin API keys (interactive session only).
    let (_, _, raw_key_res, key_json) = send(
        &app,
        Method::POST,
        "/api/v1/security/api-keys",
        &admin_hdrs,
        Some(json!({ "name": "wave6b-admin-key" })),
    )
    .await;
    let admin_key = key_json["raw_key"]
        .as_str()
        .unwrap_or_else(|| panic!("expected api key in response: {raw_key_res}"));
    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/requests",
        &[("X-Api-Key", admin_key)],
        Some(json!({ "movie_limit": 0 })),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::FORBIDDEN,
        "Admin API key must be rejected on PUT /api/v1/settings/requests: {raw}"
    );
}

#[tokio::test]
async fn wave6c_invite_audit_redaction_and_email_status_public_url() {
    let (_dir, _rt, app) = boot_test_env("wave6c_invite_http.sqlite").await;

    let (status, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let admin_cookie = admin_cookie.expect("admin session cookie");
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Trigger CSRF 403 on invite redemption path with a raw invite code.
    let secret_code = "SUPER_SECRET_INVITE_CODE_W6C";
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        &format!("/api/v1/auth/invites/{secret_code}/accept-local"),
        &[("Cookie", admin_cookie.as_str())],
        Some(json!({ "username": "nope", "password": "Password123456!" })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let mut has_redacted = false;
    let mut last_raw_logs = String::new();
    for _ in 0..20 {
        let (st, _, raw_logs, logs_json) = send(
            &app,
            Method::GET,
            "/api/v1/security/audit-logs?page_size=50",
            &admin_hdrs,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "audit logs failed: {raw_logs}");
        assert!(
            !raw_logs.contains(secret_code),
            "audit logs leaked raw invite code: {raw_logs}"
        );
        has_redacted = logs_json["items"].as_array().is_some_and(|items| {
            items.iter().any(|it| {
                it["details"]["path"].as_str()
                    == Some("/api/v1/auth/invites/REDACTED/accept-local")
            })
        });
        last_raw_logs = raw_logs;
        if has_redacted {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(
        has_redacted,
        "expected redacted invite path in audit logs: {last_raw_logs}"
    );

    // Configure public_url and verify GET /api/v1/invites/email-status exposes it cleanly.
    let (st, _, raw_get, mut general_body) = send(
        &app,
        Method::GET,
        "/api/v1/settings/general",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "get general failed: {raw_get}");
    general_body["public_url"] = json!("https://marquee.example.test/");
    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        "/api/v1/settings/general",
        &admin_hdrs,
        Some(general_body),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "set public_url failed: {raw}");

    let (st, _, raw_email_status, email_status) = send(
        &app,
        Method::GET,
        "/api/v1/invites/email-status",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "email-status failed: {raw_email_status}");
    assert_eq!(
        email_status["public_url"].as_str(),
        Some("https://marquee.example.test"),
        "expected trimmed public_url in email-status: {raw_email_status}"
    );
}

#[tokio::test]
async fn wave1_http_update_delegate_search_requesters_and_bulk() {
    let (_dir, rt, app) = boot_test_env("requests_wave1_http.sqlite").await;

    let (st, admin_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/setup",
        &[("X-Requested-With", "Marquee")],
        Some(json!({
            "username": "admin",
            "email": "admin@example.test",
            "password": "AdminPassword123!"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let admin_cookie = admin_cookie.unwrap();
    let admin_hdrs = [
        ("Cookie", admin_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    let (st, _, _, policies) = send(
        &app,
        Method::GET,
        "/api/v1/iam/roles/request-policies",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let requester_role_id = json_id(
        &policies
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["role_name"] == ROLE_REQUESTER)
            .unwrap()["role_id"],
    );

    // Create alice (Requester).
    let (st, _, raw, alice_created) = send(
        &app,
        Method::POST,
        "/api/v1/iam/users",
        &admin_hdrs,
        Some(json!({
            "username": "alice",
            "password": "AlicePassword123!",
            "role_ids": [requester_role_id]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create alice failed: {raw}");
    let alice_id = alice_created["id"].as_str().unwrap().to_string();

    let (st, alice_cookie, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        &[("X-Requested-With", "Marquee")],
        Some(json!({ "username": "alice", "password": "AlicePassword123!" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let alice_cookie = alice_cookie.unwrap();
    let alice_hdrs = [
        ("Cookie", alice_cookie.as_str()),
        ("X-Requested-With", "Marquee"),
    ];

    // Pick any movie quality profile and grant to Requester (manual approve).
    let prof_id = rt
        .quality
        .list_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.media_type == marquee_domain::VirtualMediaType::Movie)
        .expect("seeded movie profile")
        .id
        .as_i64();

    let (st, _, raw, _) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/iam/roles/{requester_role_id}/request-policy"),
        &admin_hdrs,
        Some(json!({
            "profile_grants": [{
                "media_type": "movie",
                "quality_profile_id": prof_id.to_string(),
                "auto_approve": false
            }],
            "quota": {}
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "grant policy failed: {raw}");

    // Requester denied on /requesters and /bulk.
    let (st, _, _, _) = send(&app, Method::GET, "/api/v1/requests/requesters", &alice_hdrs, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _, _) = send(
        &app,
        Method::POST,
        "/api/v1/requests/bulk",
        &alice_hdrs,
        Some(json!({ "action": "decline", "request_ids": ["1"] })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Admin sees alice in /requesters.
    let (st, _, raw, req_users) =
        send(&app, Method::GET, "/api/v1/requests/requesters", &admin_hdrs, None).await;
    assert_eq!(st, StatusCode::OK, "list requesters failed: {raw}");
    assert!(
        req_users
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["user_id"].as_str() == Some(alice_id.as_str()))
    );

    // Alice creates a pending movie request.
    let (st, _, raw, created) = send(
        &app,
        Method::POST,
        "/api/v1/requests",
        &alice_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 880_001,
            "title": "Searchable Wave One",
            "year": 2025,
            "quality_profile_id": prof_id.to_string(),
            "note": "initial"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "create request failed: {raw}");
    let req_id = created["id"].as_str().unwrap().to_string();

    // Alice updates her pending request note.
    let (st, _, raw, updated) = send(
        &app,
        Method::PUT,
        &format!("/api/v1/requests/{req_id}"),
        &alice_hdrs,
        Some(json!({ "note": "updated via PUT" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "update request failed: {raw}");
    assert_eq!(updated["note"].as_str(), Some("updated via PUT"));

    // Admin searches with ?q=.
    let (st, _, raw, search_res) = send(
        &app,
        Method::GET,
        "/api/v1/requests?q=wave%20one",
        &admin_hdrs,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "search requests failed: {raw}");
    assert_eq!(search_res["items"].as_array().unwrap().len(), 1);

    // Admin bulk declines -> succeeds.
    let (st, _, raw, bulk_res) = send(
        &app,
        Method::POST,
        "/api/v1/requests/bulk",
        &admin_hdrs,
        Some(json!({
            "action": "decline",
            "request_ids": [req_id],
            "decline_reason": "HTTP bulk test"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "bulk decline failed: {raw}");
    assert_eq!(bulk_res["succeeded"], 1);
    assert_eq!(bulk_res["failed"], 0);

    // Admin submits on behalf of alice.
    let (st, _, raw, delegated) = send(
        &app,
        Method::POST,
        "/api/v1/requests",
        &admin_hdrs,
        Some(json!({
            "media_type": "movie",
            "tmdb_id": 880_002,
            "title": "Delegated HTTP Movie",
            "year": 2025,
            "quality_profile_id": prof_id.to_string(),
            "on_behalf_of_user_id": alice_id
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "delegated create failed: {raw}");
    assert_eq!(delegated["user_id"].as_str(), Some(alice_id.as_str()));
}
