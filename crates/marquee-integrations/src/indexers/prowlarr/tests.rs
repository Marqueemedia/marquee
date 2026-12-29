//! Unit tests for Prowlarr v1 client validation, download-client URL mapping, and snapshot sync.
//!
//! Covers credential/traversal/`urlBase`/API-key header rejection, `ruTorrent` mapping,
//! non-video indexer skipping, `appMinimumSeeders`, and partial download-client failures.

use super::*;
use marquee_domain::DownloadClientType;

#[test]
fn rejects_embedded_creds_blackhole_traversal_url_base_traversal_and_bad_api_key() {
    let http = HttpClientFactory::new_default();
    assert!(
        ProwlarrClient::new(
            http.clone(),
            "http://user:pass@127.0.0.1:9696",
            SecretString::from("key".to_string()),
            false,
        )
        .is_err()
    );
    assert!(
        ProwlarrClient::new(
            http,
            "http://127.0.0.1:9696",
            SecretString::from("bad\r\nkey".to_string()),
            false,
        )
        .is_err()
    );
    assert!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[serde_json::json!({ "name": "host", "value": "http://u:p@127.0.0.1:8080" })]
        )
        .is_err()
    );
    assert!(
        build_client_url(
            DownloadClientType::Qbittorrent,
            &[
                serde_json::json!({ "name": "host", "value": "127.0.0.1" }),
                serde_json::json!({ "name": "urlBase", "value": "../../secret" }),
            ]
        )
        .is_err()
    );
    assert!(
        build_client_url(
            DownloadClientType::TorrentBlackhole,
            &[serde_json::json!({ "name": "torrentFolder", "value": "/downloads/../etc" })]
        )
        .is_err()
    );
    assert_eq!(
        map_prowlarr_download_client("ruTorrent"),
        Some(DownloadClientType::Rtorrent)
    );
}

#[tokio::test]
async fn fetch_snapshot_skips_non_video_indexers_and_warns_on_downloadclient_failure() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .and(header("X-Api-Key", "p-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({ "appName": "Prowlarr", "version": "1.30" })),
        )
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "id": 7,
                "name": "ExampleTracker",
                "enable": true,
                "protocol": "torrent",
                "priority": 10,
                "tags": [],
                "fields": [
                    { "name": "torrentBaseSettings.appMinimumSeeders", "value": 5 }
                ]
            },
            {
                "id": 8,
                "name": "AudioOnlyTracker",
                "enable": true,
                "protocol": "torrent",
                "priority": 25,
                "tags": [],
                "fields": [],
                "capabilities": {
                    "categories": [{ "id": 3000, "subCategories": [] }]
                }
            }
        ])))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/downloadclient"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&srv)
        .await;

    let client = ProwlarrClient::new(
        HttpClientFactory::new_default(),
        srv.uri(),
        SecretString::from("p-key".to_string()),
        false,
    )
    .unwrap();
    let snap = client.fetch_snapshot().await.unwrap();
    assert_eq!(snap.indexers.len(), 1);
    assert_eq!(snap.indexers[0].name, "ExampleTracker");
    assert_eq!(snap.indexers[0].minimum_seeders, 5);
    assert!(snap.download_clients.is_empty());
    assert!(
        snap.warnings
            .iter()
            .any(|w| w.contains("AudioOnlyTracker")),
        "expected warning for non-video indexer: {:?}",
        snap.warnings
    );
    assert!(
        snap.warnings
            .iter()
            .any(|w| w.contains("download clients could not be fetched")),
        "expected warning for downloadclient failure: {:?}",
        snap.warnings
    );
}
