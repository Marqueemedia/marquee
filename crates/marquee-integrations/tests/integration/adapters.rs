use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use marquee_domain::{DownloadClientType, DownloadProtocol, MediaServerType, NotificationChannelType};
use marquee_integrations::downloads::{
    AddDownloadRequest, ClientConnection, ResolvedTorrentPayload, build_download_client,
    extract_torrent_infohash, resolve_torrent_payload,
};
use marquee_integrations::http::{
    HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, read_limited_bytes, reject_cloud_metadata_url,
};
use marquee_integrations::media_servers::{
    HttpMediaServerClient, MediaServerClient, MediaServerEvent, PathMapping,
};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, HttpNotificationChannel, NotificationChannel,
    NotificationEvent, NotificationPayload, hmac_sha256_hex,
};
use marquee_integrations::resilience::{HttpResilience, TransientError, is_transient_status};
use secrecy::SecretString;
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{
    body_partial_json, body_string_contains, header, method, path, query_param,
};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

#[tokio::test]
async fn http_ssrf_and_resilience_rate_limit_and_retry() {
    assert!(reject_cloud_metadata_url("http://169.254.169.254/latest/meta-data/").is_err());
    assert!(reject_cloud_metadata_url("http://metadata.google.internal/").is_err());

    let resilience = HttpResilience::with_retry_delays(
        Duration::from_millis(5),
        Duration::from_millis(20),
        3,
    );

    // Rate limit allows 1 request/min and rejects 2nd immediate request
    resilience
        .check_rate_limit("idx:1", 1)
        .await
        .expect("first call allowed");
    assert!(resilience.check_rate_limit("idx:1", 1).await.is_err());

    // Cache stores and retrieves short-lived values
    resilience
        .put_cached("tmdb:1".to_string(), "{\"ok\":true}".to_string())
        .await;
    assert_eq!(
        resilience.get_cached("tmdb:1").await.as_deref(),
        Some("{\"ok\":true}")
    );

    // Retry transient 503 then succeed on attempt 2
    let server = MockServer::start().await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = attempts.clone();

    struct FlakyResponder(Arc<AtomicUsize>);
    impl Respond for FlakyResponder {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                ResponseTemplate::new(503).set_body_string("temporarily unavailable")
            } else {
                ResponseTemplate::new(200).set_body_string("ok-second-try")
            }
        }
    }

    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(FlakyResponder(attempts_clone))
        .mount(&server)
        .await;

    let http = HttpClientFactory::new_default().default_client().unwrap();
    let url = format!("{}/flaky", server.uri());

    let body = resilience
        .retry_transient(|| async {
            let res = http
                .get(&url)
                .send()
                .await
                .map_err(|e| TransientError::Transient(e.to_string()))?;
            let status = res.status();
            if is_transient_status(status) {
                return Err(TransientError::Transient(format!("HTTP {status}")));
            }
            if !status.is_success() {
                return Err(TransientError::Permanent(format!("HTTP {status}")));
            }
            res.text()
                .await
                .map_err(|e| TransientError::Permanent(e.to_string()))
        })
        .await
        .expect("retry succeeds on second attempt");

    assert_eq!(body, "ok-second-try");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn media_server_plex_and_jellyfin_adapters() {
    let plex_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/"))
        .and(header("X-Plex-Token", "plex-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "friendlyName": "Homelab Plex",
                "version": "1.41.5"
            }
        })))
        .mount(&plex_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/sections"))
        .and(header("X-Plex-Token", "plex-secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "MediaContainer": {
                "Directory": [
                    {
                        "key": "1",
                        "title": "Movies 4K",
                        "type": "movie",
                        "Location": [{ "path": "/media/movies" }]
                    }
                ]
            }
        })))
        .mount(&plex_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/sections/1/refresh"))
        .and(query_param("path", "/media/movies/Dune (2024)"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plex_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/library/sections/all/refresh"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&plex_server)
        .await;

    let plex = HttpMediaServerClient {
        http: HttpClientFactory::new_default(),
        server_type: MediaServerType::Plex,
        base_url: plex_server.uri(),
        api_token: SecretString::from("plex-secret".to_string()),
        allow_insecure_tls: false,
        path_mappings: vec![PathMapping {
            local_prefix: "/data/movies".to_string(),
            remote_prefix: "/media/movies".to_string(),
        }],
    };

    let info = plex.test().await.expect("plex test succeeds");
    assert_eq!(info.server_name, "Homelab Plex");
    assert_eq!(info.server_version, "1.41.5");
    assert_eq!(info.libraries.len(), 1);

    let partial = plex
        .refresh_path("/data/movies/Dune (2024)/Dune.mkv", MediaServerEvent::Import)
        .await
        .expect("plex partial refresh succeeds");
    assert!(partial.contains("Movies 4K"));

    let full = plex.refresh_all().await.expect("plex full refresh succeeds");
    assert!(full.contains("full Plex"));

    // Jellyfin (must send standard Jellyfin 10.11/12+ Authorization: MediaBrowser header)
    let jf_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/System/Info"))
        .and(wiremock::matchers::header_regex(
            "Authorization",
            r#"^MediaBrowser .*Token="jf-token""#,
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ServerName": "Homelab Jellyfin",
            "Version": "10.10.3",
            "Id": "jf-server-id-1"
        })))
        .mount(&jf_server)
        .await;

    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "ItemId": "lib-tv",
                "Name": "TV Shows",
                "CollectionType": "tvshows",
                "Locations": ["/media/tv"]
            }
        ])))
        .mount(&jf_server)
        .await;

    Mock::given(method("POST"))
        .and(path("/Library/Media/Updated"))
        .and(body_partial_json(json!({
            "Updates": [{ "Path": "/media/tv/Show/ep.mkv", "UpdateType": "Modified" }]
        })))
        .respond_with(ResponseTemplate::new(204))
        .mount(&jf_server)
        .await;

    Mock::given(method("POST"))
        .and(path("/Library/Refresh"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&jf_server)
        .await;

    let jf = HttpMediaServerClient {
        http: HttpClientFactory::new_default(),
        server_type: MediaServerType::Jellyfin,
        base_url: jf_server.uri(),
        api_token: SecretString::from("jf-token".to_string()),
        allow_insecure_tls: false,
        path_mappings: vec![PathMapping {
            local_prefix: "/data/tv".to_string(),
            remote_prefix: "/media/tv".to_string(),
        }],
    };

    let jf_info = jf.test().await.expect("jellyfin test succeeds");
    assert_eq!(jf_info.server_name, "Homelab Jellyfin");
    assert_eq!(jf_info.libraries[0].name, "TV Shows");

    let jf_partial = jf
        .refresh_path("/data/tv/Show/ep.mkv", MediaServerEvent::Upgrade)
        .await
        .expect("jellyfin targeted notify succeeds");
    assert!(jf_partial.contains("Modified"));
    jf.refresh_all().await.expect("jellyfin full refresh");
}

#[tokio::test]
async fn notification_channels_all_six_providers() {
    let server = MockServer::start().await;
    let http = HttpClientFactory::new_default();
    let payload = NotificationPayload::new(
        NotificationEvent::Import,
        "Imported <Dune>",
        "Imported 4K Remux & Atmos",
        Some(json!({ "release_title": "Dune.2024.REMUX" })),
    );

    // 1. Discord
    Mock::given(method("POST"))
        .and(path("/discord/hook"))
        .and(body_partial_json(json!({ "username": "MarqueeBot" })))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Discord,
        public_config: ChannelPublicConfig {
            username: Some("MarqueeBot".to_string()),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default()
            .with_webhook_url(format!("{}/discord/hook", server.uri())),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("discord send");

    // 2. ntfy with reverse-proxy subpath `/notify/marquee-alerts`
    Mock::given(method("POST"))
        .and(path("/notify/"))
        .and(header("Authorization", "Bearer ntfy-tok"))
        .and(body_partial_json(json!({ "topic": "marquee-alerts", "priority": 4 })))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Ntfy,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/notify/marquee-alerts", server.uri())),
            priority: Some(4),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default().with_token("ntfy-tok"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("ntfy send");

    // 3. Gotify
    Mock::given(method("POST"))
        .and(path("/gotify/message"))
        .and(header("X-Gotify-Key", "app-secret"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Gotify,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/gotify", server.uri())),
            priority: Some(7),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default().with_token("app-secret"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("gotify send");

    // 4. Pushover
    Mock::given(method("POST"))
        .and(path("/pushover"))
        .and(body_partial_json(json!({ "token": "po-app", "user": "po-user" })))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Pushover,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/pushover", server.uri())),
            priority: Some(0),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default()
            .with_token("po-app")
            .with_user_key("po-user"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("pushover send");

    // 5. Telegram (HTML escaping `<Dune>` -> `&lt;Dune&gt;` & `&` -> `&amp;`)
    Mock::given(method("POST"))
        .and(path("/tg/botbot-tok/sendMessage"))
        .and(body_string_contains("&lt;Dune&gt;"))
        .and(body_string_contains("&amp; Atmos"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Telegram,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/tg", server.uri())),
            chat_id: Some("-100123456".to_string()),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default().with_token("bot-tok"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("telegram send");

    // 6. Webhook with verified HMAC-SHA256 signature
    let body_bytes = serde_json::to_vec(&payload).unwrap();
    let expected_sig = format!("sha256={}", hmac_sha256_hex(b"wh-secret", &body_bytes));

    Mock::given(method("POST"))
        .and(path("/webhook"))
        .and(header("X-Marquee-Event", "import"))
        .and(header("X-Marquee-Signature-256", expected_sig.as_str()))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Webhook,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/webhook", server.uri())),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default().with_signing_secret("wh-secret"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("webhook send");

    // 7. Apprise stateless & stateful delivery
    Mock::given(method("POST"))
        .and(path("/apprise/notify"))
        .and(header("Authorization", "Bearer apprise-tok"))
        .and(body_partial_json(json!({
            "urls": "slack://TokenA/TokenB",
            "type": "success",
            "format": "text"
        })))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Apprise,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/apprise", server.uri())),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default()
            .with_token("apprise-tok")
            .with_apprise_urls("slack://TokenA/TokenB"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&payload)
    .await
    .expect("apprise stateless send");

    Mock::given(method("POST"))
        .and(path("/apprise/notify/homelab-key"))
        .and(body_partial_json(json!({
            "tag": "media,alerts",
            "type": "failure",
            "format": "markdown"
        })))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let failure_payload = NotificationPayload::new(
        NotificationEvent::DownloadFailed,
        "Download Failed",
        "Release stalled",
        None,
    );
    HttpNotificationChannel {
        http,
        channel_type: NotificationChannelType::Apprise,
        public_config: ChannelPublicConfig {
            url: Some(format!("{}/apprise", server.uri())),
            apprise_tags: Some("media,alerts".to_string()),
            apprise_format: Some("markdown".to_string()),
            ..Default::default()
        },
        secret_config: ChannelSecretConfig::default().with_apprise_config_key("homelab-key"),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    }
    .send(&failure_payload)
    .await
    .expect("apprise stateful send");
}

#[tokio::test]
async fn download_client_qbittorrent_cookie_and_bearer_modes() {
    let http = HttpClientFactory::new_default();

    // Cookie mode
    let cookie_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "SID=abc123; Path=/; HttpOnly")
                .set_body_string("Ok."),
        )
        .mount(&cookie_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .and(header("Cookie", "SID=abc123"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.0.3"))
        .mount(&cookie_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(header("Cookie", "SID=abc123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": "deadbeef1234",
                "name": "Movie.2024.1080p",
                "category": "movies",
                "state": "uploading",
                "size": 1024,
                "amount_left": 0,
                "progress": 1.0,
                "dlspeed": 0,
                "eta": 8640000,
                "ratio": 1.5,
                "seeding_time": 1200,
                "num_seeds": 4,
                "content_path": "/downloads/Movie.2024.1080p",
                "save_path": "/downloads"
            }
        ])))
        .mount(&cookie_srv)
        .await;

    let qbit = build_download_client(
        http.clone(),
        "dc-1",
        "qBit",
        ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: cookie_srv.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let res = qbit.test().await.expect("qbit cookie test");
    assert_eq!(res.version.as_deref(), Some("v5.0.3"));
    let queue = qbit.list_queue().await.expect("qbit queue");
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].status, "seeding");
    assert_eq!(queue[0].protocol, DownloadProtocol::Torrent);

    // Bearer API key mode (no username -> Authorization: Bearer)
    let api_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .and(header("Authorization", "Bearer qbit-api-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.2.0"))
        .mount(&api_srv)
        .await;

    let qbit_bearer = build_download_client(
        http,
        "dc-2",
        "qBit Bearer",
        ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: api_srv.uri(),
            username: None,
            secret: Some("qbit-api-key".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let bearer_res = qbit_bearer.test().await.expect("qbit bearer test");
    assert!(bearer_res.message.contains("API key"));
}

#[tokio::test]
async fn download_client_transmission_deluge_rtorrent_sab_nzbget_and_blackhole() {
    let http = HttpClientFactory::new_default();

    // 1. Transmission: 409 session negotiation -> retry -> session-get / torrent-get
    let tx_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(header("X-Transmission-Session-Id", "tx-sid-42"))
        .and(body_partial_json(json!({ "method": "session-get" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": { "version": "4.0.6" }
        })))
        .mount(&tx_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(header("X-Transmission-Session-Id", "tx-sid-42"))
        .and(body_partial_json(json!({ "method": "torrent-get" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": {
                "torrents": [
                    {
                        "id": 1,
                        "hashString": "txhash1",
                        "name": "Show.S01E01",
                        "status": 4,
                        "totalSize": 2048,
                        "leftUntilDone": 1024,
                        "percentDone": 0.5,
                        "rateDownload": 500,
                        "eta": 2,
                        "uploadRatio": 0.2,
                        "secondsSeeding": 0,
                        "metadataPercentComplete": 1.0,
                        "peersSendingToUs": 3,
                        "downloadDir": "/downloads",
                        "error": 0,
                        "errorString": "",
                        "labels": ["tv"]
                    }
                ]
            }
        })))
        .mount(&tx_srv)
        .await;
    // Lower priority fallback mock returning 409 when header is absent
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .respond_with(
            ResponseTemplate::new(409).insert_header("X-Transmission-Session-Id", "tx-sid-42"),
        )
        .with_priority(10)
        .mount(&tx_srv)
        .await;

    let tx_client = build_download_client(
        http.clone(),
        "tx-1",
        "Transmission",
        ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: tx_srv.uri(),
            username: Some("user".to_string()),
            secret: Some("pass".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert_eq!(tx_client.test().await.unwrap().version.as_deref(), Some("4.0.6"));
    let tx_q = tx_client.list_queue().await.unwrap();
    assert_eq!(tx_q[0].external_id, "txhash1");
    assert_eq!(tx_q[0].category.as_deref(), Some("tv"));

    // 2. Deluge: auth.login + web.connected=false -> web.get_hosts -> web.connect -> daemon.info
    let deluge_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "auth.login" })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "_session_id=deluge1; Path=/")
                .set_body_json(json!({ "result": true, "error": null })),
        )
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "web.connected" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": false, "error": null })))
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "web.get_hosts" })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "result": [["host-1", "127.0.0.1", 58846, "localclient"]], "error": null })),
        )
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "web.connect" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true, "error": null })))
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "daemon.get_version" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": null, "error": "unknown" })))
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "daemon.info" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": "1.3.15", "error": null })))
        .mount(&deluge_srv)
        .await;

    let deluge_client = build_download_client(
        http.clone(),
        "dl-1",
        "Deluge",
        ClientConnection {
            client_type: DownloadClientType::Deluge,
            base_url: deluge_srv.uri(),
            username: None,
            secret: Some("deluge".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert_eq!(deluge_client.test().await.unwrap().version.as_deref(), Some("1.3.15"));

    // 3. rTorrent XML-RPC
    let rtorrent_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("system.client_version"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "<methodResponse><params><param><value><string>0.9.8</string></value></param></params></methodResponse>",
        ))
        .mount(&rtorrent_srv)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("d.multicall2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<methodResponse><params><param><value><array><data><value><array><data>
<value><string>RTHASH1</string></value>
<value><string>Anime.01</string></value>
<value><string>anime</string></value>
<value><i8>500</i8></value>
<value><i8>0</i8></value>
<value><i8>0</i8></value>
<value><i8>2000</i8></value>
<value><i8>1</i8></value>
<value><i8>1</i8></value>
<value><string>/dl</string></value>
<value><string>/dl/Anime.01</string></value>
<value><string></string></value>
</data></array></value></data></array></value></param></params></methodResponse>"#,
        ))
        .mount(&rtorrent_srv)
        .await;

    let rt_client = build_download_client(
        http.clone(),
        "rt-1",
        "rTorrent",
        ClientConnection {
            client_type: DownloadClientType::Rtorrent,
            base_url: rtorrent_srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert_eq!(rt_client.test().await.unwrap().version.as_deref(), Some("0.9.8"));
    let rt_q = rt_client.list_queue().await.unwrap();
    assert_eq!(rt_q[0].external_id, "RTHASH1");
    assert_eq!(rt_q[0].seed_ratio, Some(2.0));

    // 4. SABnzbd
    let sab_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "version"))
        .and(query_param("apikey", "sab-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "version": "4.4.1" })))
        .mount(&sab_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("mode", "queue"))
        .and(query_param("apikey", "sab-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "queue": { "kbpersec": "0", "slots": [] }
        })))
        .mount(&sab_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("mode=addurl"))
        .and(body_string_contains("apikey=sab-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "status": true, "nzo_ids": ["SABnzbd_nzo_99"] })),
        )
        .mount(&sab_srv)
        .await;

    let sab_client = build_download_client(
        http.clone(),
        "sab-1",
        "SABnzbd",
        ClientConnection {
            client_type: DownloadClientType::Sabnzbd,
            base_url: sab_srv.uri(),
            username: None,
            secret: Some("sab-key".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert_eq!(sab_client.test().await.unwrap().version.as_deref(), Some("4.4.1"));
    let added_sab = sab_client
        .add(&AddDownloadRequest {
            download_url: "https://nzb.example/get?id=1".to_string(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "Movie.2024".to_string(),
            category: "movies".to_string(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(added_sab.external_id.as_deref(), Some("SABnzbd_nzo_99"));

    // 5. NZBGet
    let nzbget_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_partial_json(json!({ "method": "version" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": "24.3", "error": null })))
        .mount(&nzbget_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_partial_json(json!({ "method": "listgroups" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": [], "error": null })))
        .mount(&nzbget_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_partial_json(json!({ "method": "history" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": [], "error": null })))
        .mount(&nzbget_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_partial_json(json!({ "method": "append" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": 77, "error": null })))
        .mount(&nzbget_srv)
        .await;

    let nzbget_client = build_download_client(
        http.clone(),
        "nzb-1",
        "NZBGet",
        ClientConnection {
            client_type: DownloadClientType::Nzbget,
            base_url: nzbget_srv.uri(),
            username: Some("nzbget".to_string()),
            secret: Some("tegbzn6789".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert_eq!(nzbget_client.test().await.unwrap().version.as_deref(), Some("24.3"));
    assert!(nzbget_client.list_queue().await.unwrap().is_empty());
    let added_nzb = nzbget_client
        .add(&AddDownloadRequest {
            download_url: "https://nzb.example/item.nzb".to_string(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "Series.S01E01".to_string(),
            category: "tv".to_string(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(added_nzb.external_id.as_deref(), Some("77"));

    // 6. Blackhole (temp watch + completed dirs)
    let bh_dir = TempDir::new().unwrap();
    let watch_dir = bh_dir.path().join("watch");
    let completed_dir = bh_dir.path().join("completed");
    tokio::fs::create_dir_all(&watch_dir).await.unwrap();
    tokio::fs::create_dir_all(&completed_dir).await.unwrap();
    tokio::fs::write(completed_dir.join("Done.Movie.2024.mkv"), b"video")
        .await
        .unwrap();

    let bh_client = build_download_client(
        http,
        "bh-1",
        "Blackhole",
        ClientConnection {
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: watch_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: Some(completed_dir.to_string_lossy().to_string()),
        },
    );
    assert!(bh_client.test().await.unwrap().ok);
    bh_client
        .add(&AddDownloadRequest {
            download_url: "http://ignored".to_string(),
            torrent_bytes: Some(
                b"d8:announce1:x4:infod6:pieces20:01234567890123456789ee".to_vec(),
            ),
            nzb_bytes: None,
            title: "My.Release".to_string(),
            category: "movies".to_string(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(watch_dir.join("My.Release.torrent").exists());

    let bh_q = bh_client.list_queue().await.unwrap();
    assert_eq!(bh_q.len(), 1);
    assert_eq!(bh_q[0].external_id, "Done.Movie.2024.mkv");

    bh_client
        .remove("Done.Movie.2024.mkv", true)
        .await
        .unwrap();
    assert!(!completed_dir.join("Done.Movie.2024.mkv").exists());
}

#[tokio::test]
async fn download_client_session_caching_and_invalidation() {
    let http = HttpClientFactory::new_default();

    // 1. qBittorrent session SID caching across test() + list_queue() (auth/login hit ONCE)
    let qbit_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "SID=cached-qbit-sid; Path=/; HttpOnly")
                .set_body_string("Ok."),
        )
        .expect(1)
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/app/version"))
        .and(header("Cookie", "SID=cached-qbit-sid"))
        .respond_with(ResponseTemplate::new(200).set_body_string("v5.1.0"))
        .mount(&qbit_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .and(header("Cookie", "SID=cached-qbit-sid"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbit_srv)
        .await;

    let qbit_client = build_download_client(
        http.clone(),
        "qbit-cache",
        "qBit Cached",
        ClientConnection {
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert!(qbit_client.test().await.unwrap().ok);
    assert!(qbit_client.list_queue().await.unwrap().is_empty());

    // 2. Transmission X-Transmission-Session-Id caching across test() + list_queue() (409 hit ONCE)
    let tx_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(header("X-Transmission-Session-Id", "tx-cached-99"))
        .and(body_partial_json(json!({ "method": "session-get" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": { "version": "4.0.6" }
        })))
        .mount(&tx_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(header("X-Transmission-Session-Id", "tx-cached-99"))
        .and(body_partial_json(json!({ "method": "torrent-get" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": { "torrents": [] }
        })))
        .mount(&tx_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .respond_with(
            ResponseTemplate::new(409).insert_header("X-Transmission-Session-Id", "tx-cached-99"),
        )
        .expect(1)
        .with_priority(10)
        .mount(&tx_srv)
        .await;

    let tx_client = build_download_client(
        http.clone(),
        "tx-cache",
        "Transmission Cached",
        ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: tx_srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert!(tx_client.test().await.unwrap().ok);
    assert!(tx_client.list_queue().await.unwrap().is_empty());

    // 4. Deluge tracker 403 error message in JSON-RPC error must NOT trigger re-login replay.
    let deluge_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "auth.login" })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "_session_id=deluge-sid; Path=/")
                .set_body_json(json!({ "result": true, "error": null })),
        )
        .expect(1)
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "web.connected" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "result": true, "error": null })))
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/json"))
        .and(body_partial_json(json!({ "method": "core.add_torrent_url" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": null,
            "error": { "code": 4, "message": "Tracker returned 403 Forbidden" }
        })))
        .expect(1)
        .mount(&deluge_srv)
        .await;
    let deluge_dc = build_download_client(
        http.clone(),
        "deluge-no-replay",
        "Deluge",
        ClientConnection {
            client_type: DownloadClientType::Deluge,
            base_url: deluge_srv.uri(),
            username: None,
            secret: Some("pass".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert!(
        deluge_dc
            .add(&AddDownloadRequest {
                download_url: "https://tracker.example/test.torrent".to_string(),
                torrent_bytes: None,
                nzb_bytes: None,
                title: "Test.Release".to_string(),
                category: String::new(),
                tags: Vec::new(),
                paused: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                ..Default::default()
            })
            .await
            .is_err()
    );

    // 5. cached_session_invalidate_if_matches preserves newly refreshed cookies.
    http.cached_session_put("qbit:test".to_string(), "SID=new".to_string())
        .await;
    assert!(
        !http
            .cached_session_invalidate_if_matches("qbit:test", "SID=old")
            .await
    );
    assert_eq!(
        http.cached_session_get("qbit:test").await.as_deref(),
        Some("SID=new")
    );
    assert!(
        http.cached_session_invalidate_if_matches("qbit:test", "SID=new")
            .await
    );

}

#[tokio::test]
async fn download_client_input_guards_and_bencode_safety() {
    let http = HttpClientFactory::new_default();

    // 3. rTorrent rejects injected inline category syntax
    let rt_client = build_download_client(
        http.clone(),
        "rt-sec",
        "rTorrent",
        ClientConnection {
            client_type: DownloadClientType::Rtorrent,
            base_url: "http://127.0.0.1:9".to_string(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let rt_err = rt_client
        .add(&AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
                .to_string(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "Test".to_string(),
            category: "movies;d.erase=".to_string(),
            tags: Vec::new(),
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .expect_err("rTorrent must reject command-injection characters in category");
    assert!(rt_err.to_string().contains("category"));

    // 4. SABnzbd rejects destructive wildcards / comma lists in remove()
    let sab_client = build_download_client(
        http.clone(),
        "sab-sec",
        "SABnzbd",
        ClientConnection {
            client_type: DownloadClientType::Sabnzbd,
            base_url: "http://127.0.0.1:9".to_string(),
            username: None,
            secret: Some("k".to_string()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    assert!(sab_client.remove("all", true).await.is_err());
    assert!(sab_client.remove("nzo_1,nzo_2", true).await.is_err());

    // 5. Bencode .torrent infohash extraction + non-ASCII UTF-8 safety
    let torrent_bytes =
        b"d8:announce15:http://ex.local4:infod4:name4:test12:piece lengthi16384e6:pieces20:0123456789abcdefghijee";
    let hash = extract_torrent_infohash(torrent_bytes).expect("infohash extracted");
    assert_eq!(hash.len(), 40);
    assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));

    assert!(
        resolve_torrent_payload(&http, "日本語magnet:", false)
            .await
            .is_err()
    );
    let unicode_magnet = resolve_torrent_payload(
        &http,
        "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=%E6%97%A5%E6%9C%AC%E8%AA%9E",
        false,
    )
    .await
    .unwrap();
    assert!(matches!(unicode_magnet, ResolvedTorrentPayload::Url(_)));

    // 1. validate_download_url blocks file://, local paths, metadata SSRF, magnets on Usenet, and newline injection.
    assert!(resolve_torrent_payload(&http, "file:///etc/passwd", false).await.is_err());
    assert!(resolve_torrent_payload(&http, "/etc/passwd", false).await.is_err());

    let bad_req = |url: &str| AddDownloadRequest {
        download_url: url.to_string(),
        torrent_bytes: None,
        nzb_bytes: None,
        title: "Test.Release".to_string(),
        category: String::new(),
        tags: Vec::new(),
        paused: false,
        seed_ratio_limit: None,
        seed_time_limit_mins: None,
        ..Default::default()
    };

    for client_type in [
        DownloadClientType::Qbittorrent,
        DownloadClientType::Transmission,
        DownloadClientType::Deluge,
        DownloadClientType::Rtorrent,
        DownloadClientType::Sabnzbd,
        DownloadClientType::Nzbget,
    ] {
        let dc = build_download_client(
            http.clone(),
            "sec",
            "Client",
            ClientConnection {
                client_type,
                base_url: "http://127.0.0.1:9".to_string(),
                username: None,
                secret: None,
                ignore_tls_errors: false,
                completed_path: None,
            },
        );
        assert!(dc.add(&bad_req("file:///etc/passwd")).await.is_err());
        assert!(
            dc.add(&bad_req("http://169.254.169.254/latest/meta-data/"))
                .await
                .is_err()
        );
        assert!(
            dc.add(&bad_req(
                "https://ok.example/a.torrent\nmagnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
            ))
            .await
            .is_err()
        );
    }

    // 6. Custom Debug redacts URLs/secrets on AddDownloadRequest and ChannelPublicConfig.
    let req_dbg = format!(
        "{:?}",
        bad_req("https://tracker.example/download.php?passkey=TOPSECRET99")
    );
    assert!(!req_dbg.contains("TOPSECRET99"));
    let pub_dbg = format!(
        "{:?}",
        ChannelPublicConfig {
            url: Some("https://user:PASS99@ntfy.example/topic".to_string()),
            ..Default::default()
        }
    );
    assert!(!pub_dbg.contains("PASS99"));
}

#[tokio::test]
async fn http_redirect_ssrf_and_notification_error_redaction() {
    let http = HttpClientFactory::new_default();

    // 6. resolve_torrent_payload blocks cloud metadata redirect (does NOT fall back to URL)
    let ssrf_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/redirect"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "http://169.254.169.254/latest/meta-data"),
        )
        .mount(&ssrf_srv)
        .await;
    assert!(
        resolve_torrent_payload(&http, &format!("{}/redirect", ssrf_srv.uri()), false)
            .await
            .is_err()
    );

    // 7. read_limited_bytes enforces hard upper bound
    let big_srv = MockServer::start().await;
    let oversized = vec![b'x'; SMALL_MAX_RESPONSE_BYTES + 128];
    Mock::given(method("GET"))
        .and(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(oversized))
        .mount(&big_srv)
        .await;
    let client = http.get_or_build_no_redirects(false, None).await.unwrap();
    let res = client
        .get(format!("{}/big", big_srv.uri()))
        .send()
        .await
        .unwrap();
    assert!(read_limited_bytes(res, SMALL_MAX_RESPONSE_BYTES).await.is_err());

    // 2. Notification HTTP errors preserve provider prose and redact embedded URLs/tokens.
    let discord_srv = MockServer::start().await;
    let webhook_path = "/api/v10/webhooks/123456/super-secret-hook-tok";
    let body_msg = format!(
        "Invalid Webhook Token for {}{}",
        discord_srv.uri(),
        webhook_path
    );
    Mock::given(method("POST"))
        .and(path(webhook_path))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({ "message": body_msg })))
        .mount(&discord_srv)
        .await;
    let channel = HttpNotificationChannel {
        http: http.clone(),
        channel_type: NotificationChannelType::Discord,
        public_config: ChannelPublicConfig::default(),
        secret_config: ChannelSecretConfig::default()
            .with_webhook_url(format!("{}{}", discord_srv.uri(), webhook_path)),
        allow_insecure_tls: false,
        excluded_data_dir: None,
    };
    let notif_err = channel
        .send(&NotificationPayload::new(
            NotificationEvent::Test,
            "Test",
            "Hello",
            None,
        ))
        .await
        .expect_err("401 should fail");
    let err_str = notif_err.to_string();
    assert!(err_str.contains("Invalid Webhook Token"));
    assert!(!err_str.contains("super-secret-hook-tok"));

    // 3. Redirect-blocked SSRF fails immediately on attempt 1 in send_with_retry.
    let redirect_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ssrf"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "http://169.254.169.254/latest/meta-data"),
        )
        .expect(1)
        .mount(&redirect_srv)
        .await;
    let resilience = HttpResilience::new();
    let default_client = http.default_client().unwrap();
    let ssrf_err = resilience
        .send_with_retry("test", || default_client.get(format!("{}/ssrf", redirect_srv.uri())))
        .await
        .expect_err("redirect to metadata must fail");
    assert!(ssrf_err
        .to_string()
        .contains("Blocked outbound request targeting restricted address"));
}

#[tokio::test]
async fn torrent_client_lifecycle_quirks_rtorrent_remove_and_best_effort_post_add() {
    let http = HttpClientFactory::new_default();

    // 1. rTorrent remove(..., delete_files=true) calls d.erase and succeeds instead of bailing.
    let rt_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("d.erase"))
        .and(body_string_contains("0123456789ABCDEF0123456789ABCDEF01234567"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "<methodResponse><params><param><value><i4>0</i4></value></param></params></methodResponse>",
        ))
        .expect(1)
        .mount(&rt_srv)
        .await;
    let rt_client = build_download_client(
        http.clone(),
        "rt-erase",
        "rTorrent",
        ClientConnection {
            client_type: DownloadClientType::Rtorrent,
            base_url: rt_srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    rt_client
        .remove("0123456789ABCDEF0123456789ABCDEF01234567", true)
        .await
        .expect("rTorrent d.erase should succeed even when delete_files=true");

    // 2. Transmission add_download retries torrent-set without labels on <3.0 error, and still
    //    returns Ok(hash) even if post-add torrent-set fails.
    let tx_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(body_string_contains("torrent-add"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": { "torrent-added": { "hashString": "txhash1234" } }
        })))
        .mount(&tx_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(body_string_contains("torrent-set"))
        .and(body_string_contains("labels"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "unrecognized argument: labels",
            "arguments": {}
        })))
        .expect(1)
        .mount(&tx_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/transmission/rpc"))
        .and(body_string_contains("torrent-set"))
        .and(body_string_contains("seedRatioLimit"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "arguments": {}
        })))
        .expect(1)
        .mount(&tx_srv)
        .await;

    let tx_client = build_download_client(
        http.clone(),
        "tx-quirk",
        "Transmission",
        ClientConnection {
            client_type: DownloadClientType::Transmission,
            base_url: tx_srv.uri(),
            username: None,
            secret: None,
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let tx_added = tx_client
        .add(&AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "Test.Movie.2025".into(),
            category: "movies".into(),
            tags: vec!["4k".into()],
            paused: false,
            seed_ratio_limit: Some(1.5),
            seed_time_limit_mins: Some(60),
            ..Default::default()
        })
        .await
        .expect("Transmission add should succeed even if labels torrent-set fails");
    assert_eq!(tx_added.external_id.as_deref(), Some("txhash1234"));

    // 3. Deluge add_download returns Ok(hash) even if core.set_torrent_options fails.
    let deluge_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("auth.login"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", "_session_id=deluge-q; Path=/")
                .set_body_json(json!({ "result": true, "error": null })),
        )
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("web.connected"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "result": true, "error": null })),
        )
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("core.add_torrent_magnet"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "delugehash999",
            "error": null
        })))
        .mount(&deluge_srv)
        .await;
    Mock::given(method("POST"))
        .and(body_string_contains("core.set_torrent_options"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": null,
            "error": { "message": "temporary options error", "code": 2 }
        })))
        .mount(&deluge_srv)
        .await;

    let deluge_client = build_download_client(
        http,
        "deluge-quirk",
        "Deluge",
        ClientConnection {
            client_type: DownloadClientType::Deluge,
            base_url: deluge_srv.uri(),
            username: None,
            secret: Some("pass".into()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let del_added = deluge_client
        .add(&AddDownloadRequest {
            download_url: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".into(),
            torrent_bytes: None,
            nzb_bytes: None,
            title: "Test.Movie.2025".into(),
            category: String::new(),
            tags: vec![],
            paused: false,
            seed_ratio_limit: Some(2.0),
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .expect("Deluge add should succeed even if set_torrent_options fails");
    assert_eq!(del_added.external_id.as_deref(), Some("delugehash999"));
}

#[tokio::test]
async fn nzb_prefetch_with_proxy_sabnzbd_addfile_and_nzbget_base64_append() {
    use base64::Engine as _;
    use marquee_integrations::downloads::{
        ResolvedNzbPayload, looks_like_nzb_xml, resolve_nzb_payload_with_proxy,
    };

    let nzb_xml = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<nzb xmlns=\"http://www.newzbin.com/DTD/2003/nzb\"><file subject=\"Test\"/></nzb>";
    assert!(looks_like_nzb_xml(nzb_xml));
    assert!(!looks_like_nzb_xml(b"<html><body>Login required</body></html>"));

    // 1. Pre-fetch valid NZB XML directly & fall back to URL on HTML response
    let idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/valid.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(nzb_xml.to_vec()))
        .mount(&idx_srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/dl/html.nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>Login</html>"))
        .mount(&idx_srv)
        .await;

    let http = HttpClientFactory::new_default();
    let valid_url = format!("{}/dl/valid.nzb", idx_srv.uri());
    let resolved = resolve_nzb_payload_with_proxy(&http, &valid_url, false, None)
        .await
        .expect("nzb prefetch");
    let fetched_bytes = match resolved {
        ResolvedNzbPayload::NzbBytes(b) => b,
        other => panic!("expected NzbBytes, got {other:?}"),
    };
    assert_eq!(fetched_bytes, nzb_xml);

    let html_url = format!("{}/dl/html.nzb", idx_srv.uri());
    let fallback = resolve_nzb_payload_with_proxy(&http, &html_url, false, None)
        .await
        .expect("html fallback");
    assert!(matches!(fallback, ResolvedNzbPayload::Url(u) if u == html_url));

    // 2. SABnzbd add with `nzb_bytes` uploads multipart via `mode=addfile` (params in body, not query)
    let sab_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api"))
        .and(body_string_contains("name=\"mode\""))
        .and(body_string_contains("addfile"))
        .and(body_string_contains("name=\"apikey\""))
        .and(body_string_contains("sab-key"))
        .and(body_string_contains("name=\"cat\""))
        .and(body_string_contains("movies"))
        .and(body_string_contains("<nzb"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": true,
            "nzo_ids": ["SABnzbd_nzo_addfile1"]
        })))
        .mount(&sab_srv)
        .await;

    let sab_client = build_download_client(
        http.clone(),
        "sab-file",
        "SAB",
        ClientConnection {
            client_type: DownloadClientType::Sabnzbd,
            base_url: sab_srv.uri(),
            username: None,
            secret: Some("sab-key".into()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let sab_added = sab_client
        .add(&AddDownloadRequest {
            download_url: "https://unreachable.indexer/dl/1.nzb".into(),
            torrent_bytes: None,
            nzb_bytes: Some(fetched_bytes.clone()),
            title: "Dungeons & Dragons: Honor Among Thieves (2023)".into(),
            category: "movies".into(),
            tags: vec![],
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .expect("SABnzbd addfile should succeed");
    assert_eq!(sab_added.external_id.as_deref(), Some("SABnzbd_nzo_addfile1"));

    // 3. NZBGet add with `nzb_bytes` sends base64-encoded XML in JSON-RPC `append`
    let nzbget_srv = MockServer::start().await;
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(&fetched_bytes);
    Mock::given(method("POST"))
        .and(path("/jsonrpc"))
        .and(body_string_contains("\"method\":\"append\""))
        .and(body_string_contains(expected_b64))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "version": "1.1",
            "result": 77
        })))
        .mount(&nzbget_srv)
        .await;

    let nzbget_client = build_download_client(
        http,
        "nzbget-b64",
        "NZBGet",
        ClientConnection {
            client_type: DownloadClientType::Nzbget,
            base_url: nzbget_srv.uri(),
            username: Some("nzbget".into()),
            secret: Some("pass".into()),
            ignore_tls_errors: false,
            completed_path: None,
        },
    );
    let nzbget_added = nzbget_client
        .add(&AddDownloadRequest {
            download_url: "https://unreachable.indexer/dl/1.nzb".into(),
            torrent_bytes: None,
            nzb_bytes: Some(fetched_bytes),
            title: "Dungeons.and.Dragons.2023".into(),
            category: "movies".into(),
            tags: vec![],
            paused: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            ..Default::default()
        })
        .await
        .expect("NZBGet base64 append should succeed");
    assert_eq!(nzbget_added.external_id.as_deref(), Some("77"));
}
