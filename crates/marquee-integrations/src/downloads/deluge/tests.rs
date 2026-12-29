//! Unit tests for the Deluge Web JSON-RPC adapter.
//!
//! Exercises swarm seeder counts, `Allocating` state mapping, null URL add rejection,
//! `total_remaining` precision, and Label-plugin-missing graceful handling.

use super::*;
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn fetch_queue_uses_total_seeds_swarm_count_and_total_remaining_for_deluge() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("auth.login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "_session_id=test-deluge-sid; Path=/")
                .set_body_json(json!({ "id": 1, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("web.connected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 2, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.get_torrents_status"))
        .and(body_string_contains("total_seeds"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2,
            "result": {
                "3333333333333333333333333333333333333333": {
                    "name": "Queued.Deluge.Release",
                    "state": "Queued",
                    "total_size": 5000,
                    "total_remaining": 4321,
                    "progress": 10.0,
                    "download_payload_rate": 0,
                    "eta": 0,
                    "ratio": 0.0,
                    "seeding_time": 0,
                    "num_seeds": 0,
                    "total_seeds": 31,
                    "save_path": "/downloads",
                    "label": "marqueemovies",
                    "message": ""
                }
            },
            "error": null
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Deluge,
        base_url: srv.uri(),
        username: None,
        secret: Some("deluge".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();

    let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Deluge")
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, "queued");
    assert_eq!(items[0].seeder_count, Some(31));
    assert_eq!(items[0].remaining_bytes, 4321);
}

#[tokio::test]
async fn deluge_allocating_maps_to_queued() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("auth.login"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 1,
            "result": true,
            "error": null
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.get_torrents_status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2,
            "result": {
                "4444444444444444444444444444444444444444": {
                    "name": "Allocating.Deluge.Release",
                    "state": "Allocating",
                    "total_size": 5000,
                    "progress": 0.0,
                    "download_payload_rate": 0,
                    "eta": 0,
                    "ratio": 0.0,
                    "seeding_time": 0,
                    "num_seeds": 0,
                    "total_seeds": 10,
                    "save_path": "/downloads",
                    "label": "marqueemovies",
                    "message": ""
                }
            },
            "error": null
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Deluge,
        base_url: srv.uri(),
        username: None,
        secret: Some("deluge".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();

    let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Deluge")
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, "queued");
}

#[tokio::test]
async fn deluge_add_url_null_returns_error() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("auth.login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "_session_id=sid-1; Path=/")
                .set_body_json(json!({ "id": 1, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("web.connected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 2, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.add_torrent_url"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 2, "result": null, "error": null })),
        )
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Deluge,
        base_url: srv.uri(),
        username: None,
        secret: Some("deluge".to_string()),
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
            download_url: "https://example.com/a.torrent".into(),
            title: "Movie".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("returned null"));
}

#[tokio::test]
async fn deluge_seeding_fatal_tracker_error_preserves_seeding_status() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("auth.login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "_session_id=sid-dead; Path=/")
                .set_body_json(json!({ "id": 1, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("web.connected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 2, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.get_torrents_status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2,
            "result": {
                "5555555555555555555555555555555555555555": {
                    "name": "Trumped.Deluge.Release",
                    "state": "Seeding",
                    "total_size": 5000,
                    "total_remaining": 0,
                    "progress": 100.0,
                    "download_payload_rate": 0,
                    "eta": 0,
                    "ratio": 0.5,
                    "seeding_time": 1800,
                    "num_seeds": 0,
                    "total_seeds": 0,
                    "save_path": "/downloads",
                    "label": "marqueemovies",
                    "message": "",
                    "tracker_status": "Error: Torrent has been trumped"
                }
            },
            "error": null
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.get_torrent_status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2,
            "result": {
                "tracker_status": "Error: Torrent has been trumped",
                "message": ""
            },
            "error": null
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Deluge,
        base_url: srv.uri(),
        username: None,
        secret: Some("deluge".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();

    let items = fetch_queue(&http, &factory, &conn, &resilience, "1", "Deluge")
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].status, "seeding");
    assert_eq!(items[0].seed_time_secs, Some(1800));
    assert_eq!(
        items[0].fatal_tracker_error.as_deref(),
        Some("Error: Torrent has been trumped")
    );
    assert_eq!(
        fetch_fatal_tracker_error(
            &http,
            &factory,
            &conn,
            &resilience,
            "5555555555555555555555555555555555555555"
        )
        .await
        .unwrap()
        .as_deref(),
        Some("Error: Torrent has been trumped")
    );
}

#[tokio::test]
async fn deluge_multi_tracker_torrent_suppresses_fatal_tracker_error() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("auth.login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "_session_id=sid-multi; Path=/")
                .set_body_json(json!({ "id": 1, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("web.connected"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "id": 2, "result": true, "error": null })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_string_contains("core.get_torrent_status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 2,
            "result": {
                "tracker_status": "Error: Unregistered torrent",
                "message": "",
                "trackers": [
                    { "url": "https://a.example/announce" },
                    { "url": "https://b.example/announce" }
                ]
            },
            "error": null
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Deluge,
        base_url: srv.uri(),
        username: None,
        secret: Some("deluge".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let factory = HttpClientFactory::new_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let resilience = HttpResilience::new();

    assert_eq!(
        fetch_fatal_tracker_error(
            &http,
            &factory,
            &conn,
            &resilience,
            "6666666666666666666666666666666666666666"
        )
        .await
        .unwrap(),
        None
    );
}
