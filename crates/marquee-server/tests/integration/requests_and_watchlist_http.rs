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
    let (dir, _rt, app) = boot_test_env("requests_http.sqlite").await;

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
}
