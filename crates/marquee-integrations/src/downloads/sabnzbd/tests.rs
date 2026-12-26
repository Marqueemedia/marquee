//! Unit and wiremock tests for the SABnzbd download client adapter.
//!
//! Covers status/action-line parsing, multipart `addfile` parameter placement, required
//! `queue.slots`/`history.slots` validation, targeted history lookups, and deletion semantics.
//! Does *not* test CDH orchestration (`marquee-core`).

use super::*;
use serde_json::json;
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn maps_sab_post_processing_statuses_and_action_progress() {
    assert_eq!(map_sab_history_status("Verifying"), Some("verifying"));
    assert_eq!(map_sab_history_status("QuickCheck"), Some("verifying"));
    assert_eq!(map_sab_history_status("Repairing"), Some("repairing"));
    assert_eq!(map_sab_history_status("Extracting"), Some("unpacking"));
    assert_eq!(map_sab_history_status("Moving"), Some("moving"));
    assert_eq!(map_sab_history_status("Queued"), Some("unpacking"));
    assert_eq!(map_sab_history_status("Completed"), Some("completed"));
    assert_eq!(map_sab_history_status("Failed"), Some("failed"));
    assert_eq!(map_sab_history_status("Deleted"), None);

    assert_eq!(parse_sab_action_progress("Unpacking: 25/100 MB"), Some(25.0));
    assert_eq!(parse_sab_action_progress("Repairing: 62.5%"), Some(62.5));
    assert_eq!(parse_sab_action_progress("Verifying..."), None);
    assert_eq!(parse_sab_timeleft("9999999999999999:1:0"), Some(i64::MAX));
}

#[tokio::test]
async fn remove_download_falls_through_to_history_when_queue_returns_empty_nzo_ids() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=queue"))
        .and(body_string_contains("name=delete"))
        .and(body_string_contains("value=SABnzbd_nzo_hist1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": []
        })))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=history"))
        .and(body_string_contains("name=delete"))
        .and(body_string_contains("value=SABnzbd_nzo_hist1"))
        .and(body_string_contains("del_files=1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_hist1"]
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("test-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    remove_download(&http, &conn, "SABnzbd_nzo_hist1", true)
        .await
        .unwrap();
}

#[tokio::test]
async fn remove_download_short_circuits_when_queue_confirms_nzo_id() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=queue"))
        .and(body_string_contains("name=delete"))
        .and(body_string_contains("value=SABnzbd_nzo_q1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_q1"]
        })))
        .expect(1)
        .mount(&srv)
        .await;

    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": true })))
        .expect(0)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("test-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    remove_download(&http, &conn, "SABnzbd_nzo_q1", false)
        .await
        .unwrap();
}

#[tokio::test]
async fn fetch_history_by_ids_queries_missing_nzo_ids_beyond_150_cap() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "history"))
        .and(query_param("nzo_ids", "SABnzbd_nzo_old1,SABnzbd_nzo_old2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "history": {
                "slots": [
                    {
                        "nzo_id": "SABnzbd_nzo_old1",
                        "name": "Old.Movie.2025.2160p",
                        "category": "movies",
                        "status": "Completed",
                        "bytes": 4096,
                        "storage": "/downloads/complete/Old.Movie.2025.2160p"
                    }
                ]
            }
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("test-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let found = fetch_history_by_ids(
        &http,
        &conn,
        &HttpResilience::new(),
        "1",
        "SAB",
        &[
            "SABnzbd_nzo_old1".to_string(),
            "SABnzbd_nzo_old2".to_string(),
        ],
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].external_id, "SABnzbd_nzo_old1");
    assert_eq!(found[0].status, "completed");
    assert_eq!(
        found[0].remote_output_path.as_deref(),
        Some("/downloads/complete/Old.Movie.2025.2160p")
    );
}

#[tokio::test]
async fn remove_download_rejects_empty_nzo_ids_in_both_queue_and_history() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": []
        })))
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": []
        })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("test-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert!(
        remove_download(&http, &conn, "SABnzbd_nzo_missing", true)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn add_download_sends_recent_and_older_usenet_priority() {
    use marquee_domain::DownloadClientOptions;

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("priority=1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["nzo_recent"]
        })))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("priority=-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["nzo_older"]
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("test-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let opts = DownloadClientOptions {
        usenet_recent_priority: UsenetPriority::High,
        usenet_older_priority: UsenetPriority::Low,
        ..Default::default()
    };

    let r1 = add_download(
        &http,
        &conn,
        &AddDownloadRequest {
            download_url: "https://idx.example/get/1".to_string(),
            title: "Recent".to_string(),
            options: opts.clone(),
            is_recent: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(r1.as_deref(), Some("nzo_recent"));

    let r2 = add_download(
        &http,
        &conn,
        &AddDownloadRequest {
            download_url: "https://idx.example/get/2".to_string(),
            title: "Older".to_string(),
            options: opts,
            is_recent: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(r2.as_deref(), Some("nzo_older"));
}

#[tokio::test]
async fn addfile_sends_params_in_multipart_body_not_query() {
    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("name=\"apikey\""))
        .and(body_string_contains("secret-api-key"))
        .and(body_string_contains("name=\"mode\""))
        .and(body_string_contains("addfile"))
        .and(body_string_contains("name=\"cat\""))
        .and(body_string_contains("movies"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["nzo_mp1"]
        })))
        .expect(1)
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("secret-api-key".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let res = add_download(
        &http,
        &conn,
        &AddDownloadRequest {
            download_url: "https://idx.example/1.nzb".to_string(),
            nzb_bytes: Some(b"<?xml version=\"1.0\"?><nzb></nzb>".to_vec()),
            title: "Movie/2026".to_string(),
            category: " movies ".to_string(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(res.as_deref(), Some("nzo_mp1"));
    let reqs = srv.received_requests().await.unwrap();
    assert!(
        reqs[0].url.query().is_none(),
        "addfile must not place apikey/params in URL query string"
    );
}

#[tokio::test]
async fn fetch_queue_bails_when_queue_slots_missing() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "unexpected": true })))
        .mount(&srv)
        .await;

    let conn = ClientConnection {
        client_type: DownloadClientType::Sabnzbd,
        base_url: srv.uri(),
        username: None,
        secret: Some("k".to_string()),
        ignore_tls_errors: false,
        completed_path: None,
    };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert!(
        fetch_queue(&http, &conn, &HttpResilience::new(), "1", "SAB")
            .await
            .is_err()
    );
}

#[test]
fn sab_queue_status_maps_waiting_states_to_queued() {
    assert_eq!(
        map_sab_queue_status("Propagating"),
        Some(("queued", Some("Propagating".to_string())))
    );
    assert_eq!(
        map_sab_queue_status("Fetching"),
        Some(("queued", Some("Fetching".to_string())))
    );
    assert_eq!(
        map_sab_queue_status("Grabbing"),
        Some(("queued", Some("Grabbing".to_string())))
    );
    assert_eq!(map_sab_queue_status("Downloading"), Some(("downloading", None)));
    assert_eq!(map_sab_queue_status("Failed"), Some(("failed", None)));
    assert_eq!(map_sab_queue_status("Completed"), Some(("completed", None)));
    assert_eq!(map_sab_queue_status("Deleted"), None);
}
