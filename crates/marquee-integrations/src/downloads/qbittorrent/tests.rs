//! Unit tests for qBittorrent WebUI API v2 adapter, auth locking, and share-limit guards.
//!
//! Exercises queue pagination, tracker error filtering, `setLocation` business 403 handling,
//! HTML response rejection, and `setShareLimits` fail-closed behavior using wiremock.

use super::*;

#[test]
fn qbit_session_cookie_matches_legacy_sid_and_5_3_port_scoped_cookies() {
    assert!(auth::is_qbit_session_cookie("SID=abc123"));
    assert!(auth::is_qbit_session_cookie("QBT_SID_8080=Hu/3j0iqLAdL7b0w7Thd0Z7huuJ8rwL2"));
    assert!(auth::is_qbit_session_cookie("__Host-QBT_SID_443=xyz789"));
    assert!(auth::is_qbit_session_cookie("__Secure-QBT_SID_8443=xyz789"));
    assert!(!auth::is_qbit_session_cookie("SID="));
    assert!(!auth::is_qbit_session_cookie("QBT_SID_8080=   "));
    assert!(!auth::is_qbit_session_cookie("QBT_SID_=abc"));
    assert!(!auth::is_qbit_session_cookie("OTHER=abc123"));
}

#[tokio::test]
async fn qbit_5_3_login_accepts_204_and_qbt_sid_port_cookie() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(header("referer", srv.uri().as_str()))
        .respond_with(
            ResponseTemplate::new(204)
                .insert_header("set-cookie", "QBT_SID_8080=tok532; HttpOnly; path=/"),
        )
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .and(header("cookie", "QBT_SID_8080=tok532"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.3.2"))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: Some("admin".to_string()),
        secret: Some("marquee123".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let res = test(&http, &factory, &conn, &HttpResilience::new())
        .await
        .unwrap();
    assert!(res.ok, "expected ok, got: {:?}", res);
    assert_eq!(res.version.as_deref(), Some("v5.3.2"));
}

#[test]
fn resolve_output_path_prefers_content_path_and_joins_safe_name() {
    assert_eq!(
        resolve_output_path("/downloads/Movie (2025)", "/downloads", "Other").as_deref(),
        Some("/downloads/Movie (2025)")
    );
    assert_eq!(
        resolve_output_path("", "/downloads/", "Movie.2025.1080p.mkv").as_deref(),
        Some("/downloads/Movie.2025.1080p.mkv")
    );
    assert_eq!(
        resolve_output_path("  ", r"C:\downloads\", "Movie.2025.1080p.mkv").as_deref(),
        Some(r"C:\downloads\Movie.2025.1080p.mkv")
    );
    // Legitimate ellipsis in release titles is allowed.
    assert_eq!(
        resolve_output_path("", "/downloads", "Once.Upon.a.Time...2019.mkv").as_deref(),
        Some("/downloads/Once.Upon.a.Time...2019.mkv")
    );
}

#[test]
fn resolve_output_path_never_falls_back_to_bare_save_path_on_empty_or_unsafe_name() {
    assert_eq!(resolve_output_path("", "/downloads", ""), None);
    assert_eq!(resolve_output_path("", "/downloads", "   "), None);
    assert_eq!(resolve_output_path("", "/downloads", "."), None);
    assert_eq!(resolve_output_path("", "/downloads", ".."), None);
    assert_eq!(resolve_output_path("", "/downloads", "../escape"), None);
    assert_eq!(resolve_output_path("", "/downloads", "sub/file.mkv"), None);
    assert_eq!(resolve_output_path("", "/downloads", r"sub\file.mkv"), None);
    assert_eq!(resolve_output_path("", "/downloads", "bad\0name.mkv"), None);
    assert_eq!(resolve_output_path("", "", "Movie.mkv"), None);
}

#[tokio::test]
async fn fetch_queue_uses_swarm_num_complete_for_seeder_count() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "name": "Queued.Healthy.Swarm.2025",
                "category": "movies",
                "tags": "4k",
                "state": "queuedDL",
                "size": 1000,
                "amount_left": 1000,
                "progress": 0.0,
                "dlspeed": 0,
                "eta": 8640000,
                "num_seeds": 0,
                "num_complete": 42,
                "content_path": "/downloads/Queued.Healthy.Swarm.2025",
                "save_path": "/downloads"
            },
            {
                "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "name": "Unknown.Swarm.Connected.2025",
                "category": "movies",
                "tags": "",
                "state": "downloading",
                "size": 1000,
                "amount_left": 500,
                "progress": 0.5,
                "dlspeed": 1024,
                "eta": 10,
                "num_seeds": 3,
                "num_complete": -1,
                "content_path": "/downloads/Unknown.Swarm.Connected.2025",
                "save_path": "/downloads"
            }
        ])))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let items = fetch_queue(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit")
        .await
        .unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].status, "queued");
    assert_eq!(items[0].seeder_count, Some(42));
    assert_eq!(items[1].seeder_count, Some(3));
}

#[tokio::test]
async fn fetch_queue_supports_v2_infohash_matching_and_pagination() {
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let v2_full = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let v2_trunc = &v2_full[..40];

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": v2_trunc,
                "infohash_v1": "",
                "infohash_v2": v2_full.to_ascii_uppercase(),
                "name": "V2.Only.Release.2025",
                "state": "uploading",
                "size": 2000,
                "amount_left": 0,
                "progress": 1.0,
                "content_path": "/downloads/V2.Only.Release.2025"
            },
            {
                "hash": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "infohash_v1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "infohash_v2": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "name": "Hybrid.Release.2025",
                "state": "uploading",
                "size": 3000,
                "amount_left": 0,
                "progress": 1.0,
                "content_path": "/downloads/Hybrid.Release.2025"
            }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("limit", "2"))
        .and(query_param("offset", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "cccccccccccccccccccccccccccccccccccccccc",
                "name": "Page2.Release.2025",
                "state": "downloading",
                "size": 1000,
                "amount_left": 500,
                "progress": 0.5,
                "content_path": "/downloads/Page2.Release.2025"
            }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .and(body_string_contains(format!("hashes={v2_trunc}")))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let items = fetch_queue_paginated(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit", 2)
        .await
        .unwrap();
    assert_eq!(items.len(), 3);
    // v2-only torrent exposes full 64-char lowercase infohash_v2
    assert_eq!(items[0].external_id, v2_full);
    // Hybrid torrent keeps its 40-char v1 hash
    assert_eq!(
        items[1].external_id,
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert_eq!(items[2].title, "Page2.Release.2025");

    // Deleting with the 64-char v2 hash truncates to qBittorrent's 40-char torrent ID.
    remove_download(&http, &factory, &conn, v2_full, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn relocate_download_disables_auto_tmm_before_set_location() {
    use std::sync::{Arc, Mutex};
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let srv = MockServer::start().await;
    let call_order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
    let order_tmm = Arc::clone(&call_order);
    let order_loc = Arc::clone(&call_order);

    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setAutoManagement"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("enable=false"))
        .respond_with(move |_req: &Request| {
            order_tmm.lock().unwrap().push("setAutoManagement");
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setLocation"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("location=%2Fdata%2Fseeding%2Fmovies"))
        .respond_with(move |_req: &Request| {
            order_loc.lock().unwrap().push("setLocation");
            ResponseTemplate::new(200)
        })
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    relocate_download(&http, &factory, &conn, hash, "/data/seeding/movies")
        .await
        .unwrap();
    assert_eq!(
        *call_order.lock().unwrap(),
        vec!["setAutoManagement", "setLocation"]
    );
}

#[tokio::test]
async fn fetch_fatal_tracker_error_detects_unregistered_only_when_no_tracker_works() {
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let dead_hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let healthy_hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/trackers"))
        .and(query_param("hash", dead_hash))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "url": "** [DHT] **", "status": 2, "msg": "" },
            { "url": "https://tracker.example/announce", "status": 4, "msg": "Unregistered torrent" }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/trackers"))
        .and(query_param("hash", healthy_hash))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "url": "https://dead.example/announce", "status": 4, "msg": "Unregistered torrent" },
            { "url": "https://good.example/announce", "status": 2, "msg": "" }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    assert_eq!(
        fetch_fatal_tracker_error(&http, &factory, &conn, &HttpResilience::new(), dead_hash)
            .await
            .unwrap()
            .as_deref(),
        Some("Unregistered torrent")
    );
    assert_eq!(
        fetch_fatal_tracker_error(&http, &factory, &conn, &HttpResilience::new(), healthy_hash)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn set_seed_limits_preserves_unset_axis_from_existing_torrent_properties() {
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let hash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(query_param("hashes", hash))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": hash,
                "ratio_limit": 2.5,
                "seeding_time_limit": 1440,
                "inactive_seeding_time_limit": 720
            }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("ratioLimit=3.00"))
        .and(body_string_contains("seedingTimeLimit=1440"))
        .and(body_string_contains("inactiveSeedingTimeLimit=720"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    set_seed_limits(&http, &factory, &conn, hash, Some(3.0), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn add_download_sends_qbit_options_force_start_and_set_category() {
    use marquee_domain::DownloadClientOptions;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let hash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .and(body_string_contains("sequentialDownload"))
        .and(body_string_contains("firstLastPiecePrio"))
        .and(body_string_contains("contentLayout"))
        .and(body_string_contains("NoSubfolder"))
        .and(body_string_contains("extra-tag"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setForceStart"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("value=true"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setCategory"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("category=seeded"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let add_req = AddDownloadRequest {
        download_url: format!("magnet:?xt=urn:btih:{hash}&dn=Test"),
        title: "Test".to_string(),
        category: "movies".to_string(),
        tags: vec!["marquee".to_string()],
        options: DownloadClientOptions {
            qbit_sequential_download: true,
            qbit_first_last_piece_prio: true,
            qbit_force_start: true,
            qbit_content_layout: Some(QbitContentLayout::NoSubfolder),
            qbit_tags: vec!["extra-tag".to_string()],
            ..Default::default()
        },
        ..Default::default()
    };
    let out = add_download(&http, &factory, &conn, &add_req).await.unwrap();
    assert_eq!(out.as_deref(), Some(hash));

    set_category(&http, &factory, &conn, hash, "seeded")
        .await
        .unwrap();
}

#[tokio::test]
async fn set_category_auto_creates_on_409_and_rejects_invalid_names() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let hash = "cccccccccccccccccccccccccccccccccccccccc";

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setCategory"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("category=seeded"))
        .respond_with(ResponseTemplate::new(409))
        .up_to_n_times(1)
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/createCategory"))
        .and(body_string_contains("category=seeded"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setCategory"))
        .and(body_string_contains(format!("hashes={hash}")))
        .and(body_string_contains("category=seeded"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    set_category(&http, &factory, &conn, hash, "  seeded  ")
        .await
        .unwrap();

    assert!(set_category(&http, &factory, &conn, hash, "   ").await.is_err());
    assert!(
        set_category(&http, &factory, &conn, hash, "bad\ncat")
            .await
            .is_err()
    );
    let too_long = "a".repeat(129);
    assert!(
        set_category(&http, &factory, &conn, hash, &too_long)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn set_seed_limits_aborts_when_existing_snapshot_fetch_fails() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/setShareLimits"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let err = set_seed_limits(
        &http,
        &factory,
        &conn,
        "1111111111111111111111111111111111111111",
        Some(2.0),
        None,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("500"));
}

#[tokio::test]
async fn add_download_rejects_http_200_html_proxy_login_page() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>Login</html>"))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let err = add_download(
        &http,
        &factory,
        &conn,
        &AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            title: "Movie".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("unexpected response"));
}

#[tokio::test]
async fn fetch_queue_flags_forced_dl_as_stalled_only_when_incomplete_zero_speed_and_no_seeds() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "1111111111111111111111111111111111111111",
                "name": "Forced.Stalled.2025",
                "state": "forcedDL",
                "size": 1000,
                "amount_left": 750,
                "progress": 0.25,
                "dlspeed": 0,
                "num_seeds": 0,
                "content_path": "/downloads/Forced.Stalled.2025"
            },
            {
                "hash": "2222222222222222222222222222222222222222",
                "name": "Forced.Downloading.2025",
                "state": "forcedDL",
                "size": 1000,
                "amount_left": 750,
                "progress": 0.25,
                "dlspeed": 50000,
                "num_seeds": 0,
                "content_path": "/downloads/Forced.Downloading.2025"
            },
            {
                "hash": "3333333333333333333333333333333333333333",
                "name": "Forced.WithSeeds.2025",
                "state": "forcedDL",
                "size": 1000,
                "amount_left": 750,
                "progress": 0.25,
                "dlspeed": 0,
                "num_seeds": 2,
                "content_path": "/downloads/Forced.WithSeeds.2025"
            },
            {
                "hash": "4444444444444444444444444444444444444444",
                "name": "Forced.Complete.2025",
                "state": "forcedDL",
                "size": 1000,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "num_seeds": 0,
                "content_path": "/downloads/Forced.Complete.2025"
            }
        ])))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let items = fetch_queue(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit")
        .await
        .unwrap();
    assert_eq!(items.len(), 4);
    assert!(items[0].is_stalled);
    assert!(!items[1].is_stalled);
    assert!(!items[2].is_stalled);
    assert!(!items[3].is_stalled);
}

#[tokio::test]
async fn fetch_fatal_tracker_error_requires_all_active_trackers_fatal_and_flags_shared_root() {
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    let mixed_hash = "cccccccccccccccccccccccccccccccccccccccc";
    let trumped_hash = "dddddddddddddddddddddddddddddddddddddddd";

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/trackers"))
        .and(query_param("hash", mixed_hash))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "url": "https://dead.example/announce", "status": 4, "msg": "Unregistered torrent" },
            { "url": "https://blip.example/announce", "status": 4, "msg": "502 Bad Gateway" }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/trackers"))
        .and(query_param("hash", trumped_hash))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "url": "** [DHT] **", "status": 2, "msg": "" },
            { "url": "https://disabled.example/announce", "status": 0, "msg": "" },
            { "url": "https://tracker1.example/announce", "status": 4, "msg": "Torrent has been trumped" },
            { "url": "https://tracker2.example/announce", "status": 4, "msg": "Unregistered torrent" }
        ])))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": trumped_hash,
                "name": "Flat.Release.mkv",
                "state": "uploading",
                "size": 1000,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "content_path": "/downloads/",
                "save_path": "/downloads"
            },
            {
                "hash": mixed_hash,
                "name": "Folder.Release",
                "state": "uploading",
                "size": 1000,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "content_path": "/downloads/Folder.Release",
                "save_path": "/downloads"
            }
        ])))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    assert_eq!(
        fetch_fatal_tracker_error(&http, &factory, &conn, &HttpResilience::new(), mixed_hash)
            .await
            .unwrap(),
        None,
        "transient 502 on a second active tracker must prevent fatal tracker eviction"
    );
    assert_eq!(
        fetch_fatal_tracker_error(&http, &factory, &conn, &HttpResilience::new(), trumped_hash)
            .await
            .unwrap()
            .as_deref(),
        Some("Torrent has been trumped")
    );

    let items = fetch_queue(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit")
        .await
        .unwrap();
    assert!(items[0].output_path_is_shared_root);
    assert!(!items[1].output_path_is_shared_root);
}

#[tokio::test]
async fn cookie_mode_sends_referer_on_torrents_info_and_bearer_omits_it() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    let cookie_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .and(header("referer", cookie_srv.uri().as_str()))
        .respond_with(
            ResponseTemplate::new(204)
                .insert_header("set-cookie", "QBT_SID_8080=tok; HttpOnly; path=/"),
        )
        .expect(1)
        .mount(&cookie_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(header("cookie", "QBT_SID_8080=tok"))
        .and(header("referer", cookie_srv.uri().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&cookie_srv)
        .await;

    let cookie_conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: cookie_srv.uri(),
        username: Some("admin".to_string()),
        secret: Some("pass".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let items = fetch_queue(
        &http,
        &factory,
        &cookie_conn,
        &HttpResilience::new(),
        "1",
        "qBit Cookie",
    )
    .await
    .unwrap();
    assert!(items.is_empty());

    let bearer_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(header("authorization", "Bearer secret-key"))
        .and(|req: &Request| !req.headers.contains_key("referer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&bearer_srv)
        .await;

    let bearer_conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: bearer_srv.uri(),
        username: None,
        secret: Some("secret-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let items = fetch_queue(
        &http,
        &factory,
        &bearer_conn,
        &HttpResilience::new(),
        "2",
        "qBit Bearer",
    )
    .await
    .unwrap();
    assert!(items.is_empty());
}

#[tokio::test]
async fn fetch_queue_retries_once_on_dropped_keep_alive_connection() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = Arc::clone(&conn_count);

    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut sock, _) = listener.accept().await.unwrap();
            conn_count_srv.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            if attempt == 0 {
                let _ = sock.shutdown().await;
                drop(sock);
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
                let _ = sock.shutdown().await;
            }
        }
    });

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: format!("http://{addr}"),
        username: None,
        secret: None,
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let items = fetch_queue(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit")
        .await
        .unwrap();
    assert!(items.is_empty());
    server.await.unwrap();
    assert_eq!(conn_count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn fetch_queue_error_chain_preserves_underlying_cause() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Qbittorrent,
        base_url: srv.uri(),
        username: Some("admin".to_string()),
        secret: Some("pass".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let err = fetch_queue(&http, &factory, &conn, &HttpResilience::new(), "1", "qBit")
        .await
        .unwrap_err();
    let chain = format!("{err:#}");
    assert!(
        chain.contains("qBittorrent queue fetch failed"),
        "expected outer context in error chain, got: {chain}"
    );
    assert!(
        chain.contains("HTTP 403"),
        "expected root cause in error chain, got: {chain}"
    );
}
