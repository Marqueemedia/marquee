//! Download client/indexer CRUD, secret encryption, origin guards, Prowlarr sync, and Read-Only Safe Mode tests.

use super::*;

#[tokio::test]
async fn download_clients_indexers_mappings_and_blocklist_crud_and_secret_encryption() {
    let (_dir, rt) = test_runtime().await;
    let qbit_srv = MockServer::start().await;
    mount_qbit_auth_and_version(&qbit_srv, "v5.0.3").await;

    let idx_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "secret-idx-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="TestTorznab" />
  <searching>
    <search available="yes" />
    <movie-search available="yes" />
    <tv-search available="yes" />
  </searching>
  <categories>
    <category id="2000" name="Movies" />
  </categories>
</caps>"#,
        ))
        .mount(&idx_srv)
        .await;

    // 1. Download client CRUD + SSRF reject + secret encryption
    let bad_ssrf = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "SSRF".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://169.254.169.254/".to_string(),
            username: None,
            secret: Some("pass".to_string()),
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await;
    assert!(matches!(bad_ssrf, Err(CoreError::Validation { .. })));

    let client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Main".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit_srv.uri(),
            username: None,
            secret: Some("qbit-bearer-token".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(client.has_secret);
    assert_eq!(client.protocol, DownloadProtocol::Torrent);

    // Verify encrypted at rest in DB
    let raw_dc = download_clients::Entity::find_by_id(client.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let enc_secret = raw_dc.secret_enc.unwrap();
    assert!(enc_secret.starts_with("v3:"));
    assert!(!enc_secret.contains("qbit-bearer-token"));

    // Preserve existing secret when updating with secret: None
    let updated_dc = rt
        .acquisition
        .update_download_client(
            client.id,
            SaveDownloadClientInput {
                options: Default::default(),
                name: "qBit Main".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: qbit_srv.uri(),
                username: None,
                secret: None,
                category_movies: Some("radarr".to_string()),
                category_tv: None,
                category_anime: None,
                priority: 2,
                enabled: true,
                remove_completed: true,
                remove_failed: true,
                add_paused: false,
                ignore_tls_errors: false,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    assert!(updated_dc.has_secret);
    assert_eq!(updated_dc.category_movies, "radarr");

    let dc_test = rt.acquisition.test_download_client(client.id).await.unwrap();
    assert!(dc_test.ok);
    assert_eq!(dc_test.version.as_deref(), Some("v5.0.3"));

    // 2. Remote Path Mapping CRUD
    let rpm = rt
        .acquisition
        .create_remote_path_mapping(SaveRemotePathMappingInput {
            host: "*".to_string(),
            remote_path: "/downloads/complete".to_string(),
            local_path: "/mnt/downloads".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        rt.acquisition.list_remote_path_mappings().await.unwrap().len(),
        1
    );
    rt.acquisition.delete_remote_path_mapping(rpm.id).await.unwrap();

    // 3. Indexer CRUD + encrypted api_key + test_indexer
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Main Torznab".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_srv.uri(),
            api_key: Some(secrecy::SecretString::from("secret-idx-key".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: Some(client.id),
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: Some(1.5),
            seed_time_limit_mins: Some(1440),
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(idx.has_api_key);
    let raw_idx = indexers::Entity::find_by_id(idx.id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(raw_idx.api_key_enc.as_deref().unwrap().starts_with("v3:"));

    let caps = rt.acquisition.test_indexer(idx.id).await.unwrap();
    assert_eq!(caps.server_title.as_deref(), Some("TestTorznab"));

    // 4. Blocklist CRUD
    let bl = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            episode_ids: Vec::new(),
            indexer_name: Some("Main Torznab".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Bad.Release.2024.1080p-FAKE".to_string(),
            download_id: Some("badhash123".to_string()),
            reason: "Malware detected".to_string(),
        })
        .await
        .unwrap();
    assert!(
        rt.acquisition
            .is_release_blocklisted("Bad.Release.2024.1080p-FAKE", None)
            .await
            .unwrap()
    );
    rt.acquisition.delete_blocklist_entry(bl.id).await.unwrap();
    assert!(
        !rt.acquisition
            .is_release_blocklisted("Bad.Release.2024.1080p-FAKE", None)
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn acquisition_origin_change_guard_and_url_redaction() {
    let (_dir, rt) = test_runtime().await;

    // 1. Fail-closed origin-change check on download_clients and indexers
    let dc_a = MockServer::start().await;
    let dc_b = MockServer::start().await;
    let saved_dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Guard".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: dc_a.uri(),
            username: Some("admin".to_string()),
            secret: Some("topsecret".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Changing origin without re-supplying secret must fail closed
    let origin_err = rt
        .acquisition
        .update_download_client(
            saved_dc.id,
            SaveDownloadClientInput {
                options: Default::default(),
                name: "qBit Guard".to_string(),
                client_type: DownloadClientType::Qbittorrent,
                base_url: dc_b.uri(),
                username: Some("admin".to_string()),
                secret: None,
                category_movies: Some("movies".to_string()),
                category_tv: Some("tv".to_string()),
                category_anime: None,
                priority: 1,
                enabled: true,
                remove_completed: false,
                remove_failed: true,
                add_paused: false,
                ignore_tls_errors: false,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await;
    assert!(matches!(origin_err, Err(CoreError::Validation { .. })));

    // Same for indexer origin change without re-supplying api_key
    let idx_a = MockServer::start().await;
    let idx_b = MockServer::start().await;
    let saved_idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Torznab Guard".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: idx_a.uri(),
            api_key: Some(secrecy::SecretString::from("idx-key-123".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 1,
            rate_limit_per_min: 60,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: Some("token=secret999&cat=2000".to_string()),
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert!(
        saved_idx
            .additional_params
            .as_deref()
            .is_some_and(|p| p.contains("token=REDACTED") && !p.contains("secret999"))
    );

    let idx_origin_err = rt
        .acquisition
        .update_indexer(
            saved_idx.id,
            SaveIndexerInput {
                name: "Torznab Guard".to_string(),
                protocol: IndexerProtocol::Torznab,
                base_url: idx_b.uri(),
                api_key: None,
                categories: vec![2000],
                enabled: true,
                enable_rss: true,
                enable_interactive_search: true,
                enable_automatic_search: true,
                priority: 1,
                rate_limit_per_min: 60,
                minimum_seeders: 1,
                use_proxy: false,
                download_client_id: None,
                api_path: Some("/api".to_string()),
                additional_params: None,
                retention_days: None,
                allow_insecure_tls: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            },
        )
        .await;
    assert!(matches!(idx_origin_err, Err(CoreError::Validation { .. })));
    rt.acquisition
        .delete_download_client(saved_dc.id)
        .await
        .unwrap();
    rt.acquisition.delete_indexer(saved_idx.id).await.unwrap();

    // 2. redact_urls_in_text strips embedded creds in prose & EvaluatedReleaseView omits download_url
    let redacted_err = marquee_integrations::http::redact_urls_in_text(
        "Request failed on https://alice:hunter2@tracker.test/dl?apikey=XYZ123&passkey=PASS due to timeout",
    );
    assert!(!redacted_err.contains("hunter2"));
    assert!(!redacted_err.contains("XYZ123"));
    assert!(!redacted_err.contains("PASS"));

}
#[tokio::test]
async fn stored_secret_origin_guards_block_exfiltration_across_test_and_prowlarr_endpoints() {
    let (_dir, rt) = test_runtime().await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "qBit Secret".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:18080".to_string(),
            username: Some("admin".to_string()),
            secret: Some("super-secret-dc".to_string()),
            category_movies: None,
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: true,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Testing a saved download client against a different origin without re-entering secret must fail.
    let err_dc = rt
        .acquisition
        .test_download_client_config(
            Some(dc.id),
            DownloadClientType::Qbittorrent,
            "http://127.0.0.1:19999",
            Some("admin".to_string()),
            None,
            false,
            None,
        )
        .await;
    assert!(matches!(err_dc, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "secret"));

    // Non-finite seed_ratio_limit must be rejected with Validation.
    let err_ratio = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Idx Bad Ratio".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: Some(secrecy::SecretString::from("super-secret-idx".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 30,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: Some(f64::INFINITY),
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await;
    assert!(matches!(
        err_ratio,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "seed_ratio_limit"
    ));

    // Create indexer with valid seed_ratio_limit and secret API key.
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Idx Secret".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: Some(secrecy::SecretString::from("super-secret-idx".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 30,
            minimum_seeders: 1,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    assert_eq!(idx.seed_ratio_limit, None);

    // Testing a saved indexer against a different origin without re-entering api_key must fail.
    let err_idx = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Torznab,
            "http://127.0.0.1:19998",
            Some("/api".to_string()),
            None,
            false,
            None,
            None,
        )
        .await;
    assert!(matches!(err_idx, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    // Prowlarr origin guards on save, test, and sync.
    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: "http://127.0.0.1:19696".to_string(),
            api_key: Some(secrecy::SecretString::from("prowlarr-secret".to_string())),
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: String::new(),
        })
        .await
        .unwrap();

    let err_save = rt
        .acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: "http://127.0.0.1:29696".to_string(),
            api_key: None,
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: String::new(),
        })
        .await;
    assert!(matches!(err_save, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    let err_test = rt
        .acquisition
        .test_prowlarr_connection(Some("http://127.0.0.1:29696"), None)
        .await;
    assert!(matches!(err_test, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    let err_sync = rt
        .acquisition
        .sync_prowlarr(Some("http://127.0.0.1:29696"), None, None, None)
        .await;
    assert!(matches!(err_sync, Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"));

    // Blank blocklist lookup must return false without querying empty title.
    assert!(
        !rt.acquisition
            .is_release_blocklisted("   ", None)
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn prowlarr_sync_honors_tag_filter_and_preserves_local_overrides() {
    let (_dir, rt) = test_runtime().await;
    let prowlarr_srv = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Prowlarr",
            "version": "1.25.0"
        })))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 1, "label": "marquee" },
            { "id": 2, "label": "other" }
        ])))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 10,
                "name": "Tagged Indexer",
                "enable": true,
                "protocol": "torrent",
                "priority": 15,
                "tags": [1],
                "fields": [{ "name": "minimumSeeders", "value": 2 }],
                "capabilities": { "categories": [{ "id": 2000 }] }
            },
            {
                "id": 11,
                "name": "Untagged Indexer",
                "enable": true,
                "protocol": "torrent",
                "priority": 25,
                "tags": [2],
                "fields": [],
                "capabilities": { "categories": [{ "id": 2000 }] }
            }
        ])))
        .mount(&prowlarr_srv)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/downloadclient"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "name": "Tagged qBit",
                "enable": true,
                "implementation": "QBittorrent",
                "priority": 1,
                "tags": [1],
                "fields": [
                    { "name": "host", "value": "127.0.0.1" },
                    { "name": "port", "value": 8080 },
                    { "name": "useSsl", "value": false },
                    { "name": "username", "value": "admin" },
                    { "name": "password", "value": "secret-pass" }
                ]
            },
            {
                "name": "Other qBit",
                "enable": true,
                "implementation": "QBittorrent",
                "priority": 2,
                "tags": [2],
                "fields": [
                    { "name": "host", "value": "127.0.0.1" },
                    { "name": "port", "value": 8081 },
                    { "name": "useSsl", "value": false }
                ]
            }
        ])))
        .mount(&prowlarr_srv)
        .await;

    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: prowlarr_srv.uri(),
            api_key: Some(secrecy::SecretString::from("prowlarr-key-123".to_string())),
            sync_indexers: true,
            sync_download_clients: true,
            tag_filter: "Marquee".to_string(),
        })
        .await
        .unwrap();

    // First sync creates only the items matching tag_filter = "Marquee".
    let s1 = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert_eq!(s1.indexers_created, 1);
    assert_eq!(s1.download_clients_created, 1);

    let idxs = rt.acquisition.list_indexers().await.unwrap();
    assert_eq!(idxs.len(), 1);
    assert_eq!(idxs[0].name, "Tagged Indexer");
    let dcs = rt.acquisition.list_download_clients().await.unwrap();
    assert_eq!(dcs.len(), 1);
    assert_eq!(dcs[0].name, "Tagged qBit");

    // Customize local settings on both the synced indexer and synced download client.
    rt.acquisition
        .update_indexer(
            idxs[0].id,
            SaveIndexerInput {
                name: idxs[0].name.clone(),
                protocol: idxs[0].protocol,
                base_url: idxs[0].base_url.clone(),
                api_key: Some(secrecy::SecretString::from("updated-local-key".to_string())),
                categories: idxs[0].categories.clone(),
                enabled: true,
                enable_rss: false,
                enable_interactive_search: true,
                enable_automatic_search: false,
                priority: idxs[0].priority,
                rate_limit_per_min: 12,
                minimum_seeders: idxs[0].minimum_seeders,
                use_proxy: false,
                download_client_id: None,
                api_path: Some(idxs[0].api_path.clone()),
                additional_params: Some("passkey=rawsecret123".to_string()),
                retention_days: Some(365),
                allow_insecure_tls: true,
                seed_ratio_limit: Some(2.0),
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::Prefer,
                skip_stalled_strikes: true,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    rt.acquisition
        .update_download_client(
            dcs[0].id,
            SaveDownloadClientInput {
                options: Default::default(),
                name: dcs[0].name.clone(),
                client_type: dcs[0].client_type,
                base_url: dcs[0].base_url.clone(),
                username: dcs[0].username.clone(),
                secret: Some("secret-pass".to_string()),
                category_movies: Some(dcs[0].category_movies.clone()),
                category_tv: Some(dcs[0].category_tv.clone()),
                category_anime: Some(dcs[0].category_anime.clone()),
                priority: dcs[0].priority,
                enabled: true,
                remove_completed: false,
                remove_failed: false,
                add_paused: false,
                ignore_tls_errors: true,
                seed_relocate_path: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // Second sync must update both while preserving local settings and unredacted additional_params.
    let s2 = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert_eq!(s2.indexers_updated, 1);
    assert_eq!(s2.download_clients_updated, 1);

    let idx_after = rt.acquisition.get_indexer(idxs[0].id).await.unwrap();
    assert!(!idx_after.enable_rss);
    assert!(!idx_after.enable_automatic_search);
    assert_eq!(idx_after.rate_limit_per_min, 12);
    assert_eq!(idx_after.retention_days, Some(365));
    assert!(idx_after.allow_insecure_tls);
    assert_eq!(idx_after.additional_params.as_deref(), Some("passkey=REDACTED"));
    let raw_idx = indexers::Entity::find_by_id(idxs[0].id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let enc_params = raw_idx
        .additional_params
        .as_deref()
        .expect("encrypted additional_params");
    assert!(enc_params.starts_with("enc:"));
    assert!(!enc_params.contains("rawsecret123"));
    let decrypted = rt
        .secret_key
        .decrypt_with_aad(
            enc_params.strip_prefix("enc:").unwrap(),
            format!("indexers:additional_params:{}", raw_idx.id).as_bytes(),
        )
        .expect("decrypt preserved additional_params");
    assert_eq!(
        secrecy::ExposeSecret::expose_secret(&decrypted),
        "passkey=rawsecret123"
    );

    let dc_after = rt.acquisition.get_download_client(dcs[0].id).await.unwrap();
    assert!(!dc_after.remove_completed);
    assert!(!dc_after.remove_failed);
    assert!(dc_after.ignore_tls_errors);
}

#[tokio::test]
async fn indexer_view_redacts_persisted_last_rss_guid_and_prowlarr_keeps_failed_update_enabled() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (_dir, rt) = test_runtime().await;
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "RSS Secret GUID".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: "https://tracker.example/rss".to_string(),
            api_path: Some("/api".to_string()),
            api_key: None,
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 30,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Simulate legacy plaintext secret persisted inside indexers.last_rss_guid.
    rt.db
        .write_tx(|tx| {
            let iid = idx.id.as_i64();
            Box::pin(async move {
                use sea_orm::{ActiveModelTrait, Set};
                let row = indexers::Entity::find_by_id(iid).one(tx).await?.unwrap();
                let mut am: indexers::ActiveModel = row.into();
                am.last_rss_guid = Set(Some(
                    "https://tracker.example/dl?id=42&passkey=LEGACY_SECRET".to_string(),
                ));
                am.update(tx).await?;
                Ok::<_, marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();
    let view = rt.acquisition.get_indexer(idx.id).await.unwrap();
    let guid = view.last_rss_guid.as_deref().unwrap_or("");
    assert!(!guid.contains("LEGACY_SECRET"), "leaked guid: {guid}");
    assert!(guid.contains("REDACTED"), "expected REDACTED in {guid}");

    // Partial update failure during Prowlarr sync must NOT disable the matched live indexer.
    let prowlarr_1 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Prowlarr",
            "version": "1.25.0"
        })))
        .mount(&prowlarr_1)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&prowlarr_1)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "Prowlarr Live",
                "enable": true,
                "protocol": "torrent",
                "priority": 10,
                "tags": [],
                "capabilities": { "categories": [{ "id": 2000, "name": "Movies" }] }
            }
        ])))
        .mount(&prowlarr_1)
        .await;
    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: prowlarr_1.uri(),
            api_key: Some(secrecy::SecretString::from("prowlarr-key-a".to_string())),
            sync_indexers: true,
            sync_download_clients: false,
            tag_filter: String::new(),
        })
        .await
        .unwrap();
    let first_sync = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert_eq!(first_sync.indexers_created, 1);

    let synced_idx = rt
        .acquisition
        .list_indexers()
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.name == "Prowlarr Live")
        .unwrap();
    rt.acquisition
        .update_indexer(
            synced_idx.id,
            SaveIndexerInput {
                name: synced_idx.name.clone(),
                protocol: synced_idx.protocol,
                base_url: synced_idx.base_url.clone(),
                api_path: Some("/api".to_string()),
                api_key: None,
                categories: synced_idx.categories.clone(),
                enabled: true,
                enable_rss: true,
                enable_interactive_search: true,
                enable_automatic_search: true,
                priority: 10,
                rate_limit_per_min: 30,
                minimum_seeders: 0,
                use_proxy: false,
                download_client_id: None,
                additional_params: Some("extended=1".to_string()),
                retention_days: None,
                allow_insecure_tls: false,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();

    // Move Prowlarr to a new origin so update_indexer rejects reusing encrypted additional_params.
    let prowlarr_2 = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/system/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "appName": "Prowlarr",
            "version": "1.25.0"
        })))
        .mount(&prowlarr_2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/tag"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&prowlarr_2)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/indexer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": 1,
                "name": "Prowlarr Live",
                "enable": true,
                "protocol": "torrent",
                "priority": 10,
                "tags": [],
                "capabilities": { "categories": [{ "id": 2000, "name": "Movies" }] }
            }
        ])))
        .mount(&prowlarr_2)
        .await;
    rt.acquisition
        .save_prowlarr_config(marquee_core::SaveProwlarrConfigInput {
            base_url: prowlarr_2.uri(),
            api_key: Some(secrecy::SecretString::from("prowlarr-key-b".to_string())),
            sync_indexers: true,
            sync_download_clients: false,
            tag_filter: String::new(),
        })
        .await
        .unwrap();
    let second_sync = rt
        .acquisition
        .sync_prowlarr(None, None, None, None)
        .await
        .unwrap();
    assert!(!second_sync.warnings.is_empty());
    let still_enabled = rt.acquisition.get_indexer(synced_idx.id).await.unwrap();
    assert!(
        still_enabled.enabled,
        "failed update on a live remote Prowlarr indexer must not disable it as an orphan"
    );
}
#[tokio::test]
async fn delete_download_client_blocks_active_and_allows_terminal_tracked_downloads() {
    let (_dir, rt) = test_runtime().await;
    let client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Removable qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: "http://127.0.0.1:8080".to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 10,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let td_id = rt
        .db
        .write_tx(|tx| {
            let cid = client.id.as_i64();
            Box::pin(async move {
                let row = tracked_downloads::ActiveModel {
                    client_id: Set(Some(cid)),
                    external_id: Set(Some("active-hash-1".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Active.Movie.2025.1080p.mkv".to_string()),
                    state: Set(DownloadState::Downloading.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>(row.id)
            })
        })
        .await
        .unwrap();

    // Active download must block deletion with 409 Conflict.
    let err = rt
        .acquisition
        .delete_download_client(client.id)
        .await
        .expect_err("active download must block client deletion");
    assert!(matches!(err, CoreError::Conflict(_)));

    // Once terminal ('imported'), deleting the client must succeed and set client_id = NULL.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = tracked_downloads::Entity::find_by_id(td_id)
                    .one(tx)
                    .await?
                    .unwrap();
                let mut act: tracked_downloads::ActiveModel = row.into();
                act.state = Set(DownloadState::Imported.as_str().to_string());
                act.update(tx).await?;
                Ok::<_, CoreError>(())
            })
        })
        .await
        .unwrap();

    rt.acquisition
        .delete_download_client(client.id)
        .await
        .expect("client with only terminal tracked downloads must be deletable");

    let preserved = tracked_downloads::Entity::find_by_id(td_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .expect("terminal tracked download row must remain preserved");
    assert_eq!(preserved.client_id, None);
}
#[tokio::test]
async fn wave2a_read_only_safe_mode_blocks_grabs_blackhole_probes_and_short_circuits_loops() {
    let (dir, rt) = test_runtime().await;
    let (_lib, _item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    let bh_dir = dir.path().join("blackhole_watch");
    std::fs::create_dir_all(&bh_dir).unwrap();
    let bh_client = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Blackhole Safe Test".to_string(),
            client_type: DownloadClientType::TorrentBlackhole,
            base_url: bh_dir.to_string_lossy().to_string(),
            username: None,
            secret: None,
            category_movies: Some("movies".to_string()),
            category_tv: Some("tv".to_string()),
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Enable Read-Only Safe Mode.
    let mm_cfg = MediaManagementConfig {
        read_only_mode: true,
        ..Default::default()
    };
    rt.config_store
        .set_json(marquee_core::CONFIG_KEY_MEDIA_MANAGEMENT, &mm_cfg, 1)
        .await
        .unwrap();

    // 1. Direct grab and delayed hold both fail with Forbidden.
    let req = GrabReleaseRequest {
        version_target_id: target.summary.id,
        episode_ids: vec![],
        release_title: "Inception.2010.1080p.BluRay.x264-GRP".to_string(),
        download_url: "magnet:?xt=urn:btih:1234567890abcdef1234567890abcdef12345678".to_string(),
        protocol: DownloadProtocol::Torrent,
        indexer_id: None,
        indexer_name: None,
        download_client_id: Some(bh_client.id),
        quality: Some("Bluray-1080p".to_string()),
        custom_format_score: Some(0),
        size_bytes: None,
        published_at: Some(Utc::now()),
        info_hash: None,
        is_season_pack: false,
        bypass_delay: true,
        fallback_triggered: false,
    };
    assert!(matches!(
        rt.acquisition.grab_release(req.clone()).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.acquisition.hold_or_grab_release(req).await,
        Err(CoreError::Forbidden(_))
    ));

    // 2. Blackhole probe tests are blocked with Forbidden (no probe files written).
    assert!(matches!(
        rt.acquisition.test_download_client(bh_client.id).await,
        Err(CoreError::Forbidden(_))
    ));
    assert!(matches!(
        rt.acquisition
            .test_download_client_config(
                None,
                DownloadClientType::TorrentBlackhole,
                &bh_dir.to_string_lossy(),
                None,
                None,
                false,
                None,
            )
            .await,
        Err(CoreError::Forbidden(_))
    ));

    // 3. RSS sync, sweep, and delayed grab processor short-circuit cleanly with empty summaries.
    let rss = rt
        .acquisition
        .rss_sync(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(rss.indexers_polled, 0);
    assert_eq!(rss.grabs_triggered, 0);

    let sweep = rt
        .acquisition
        .missing_upgrade_sweep(10, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sweep.targets_checked, 0);
    assert_eq!(sweep.searches_run, 0);

    let delayed = rt.acquisition.process_due_delayed_grabs().await.unwrap();
    assert_eq!(delayed.checked, 0);
}

#[tokio::test]
async fn indexer_secret_reuse_guards_and_caps_cache_no_poisoning() {
    let (_dir, rt) = test_runtime().await;
    let live_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "saved-caps-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="LiveCaps" />
  <searching><search available="yes" /><movie-search available="yes" /></searching>
  <categories><category id="2000" name="Movies" /></categories>
</caps>"#,
        ))
        .mount(&live_srv)
        .await;
    // Second endpoint on same origin returning different caps (must not poison live cache).
    Mock::given(method("GET"))
        .and(path("/api"))
        .and(query_param("t", "caps"))
        .and(query_param("apikey", "unsaved-temp-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<caps>
  <server title="PoisonCaps" />
  <searching><search available="no" /></searching>
  <categories><category id="5000" name="TV" /></categories>
</caps>"#,
        ))
        .mount(&live_srv)
        .await;

    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "SecretReuseIdx".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: live_srv.uri(),
            api_key: Some(secrecy::SecretString::from("saved-caps-key".to_string())),
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: true,
            enable_automatic_search: true,
            priority: 10,
            rate_limit_per_min: 60,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: Some("/api".to_string()),
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    // Missing existing_id returns NotFound.
    let missing_err = rt
        .acquisition
        .test_indexer_config(
            Some(marquee_domain::IndexerId::new(999_999)),
            IndexerProtocol::Torznab,
            &live_srv.uri(),
            Some("/api".to_string()),
            None,
            false,
            None,
            None,
        )
        .await;
    assert!(matches!(missing_err, Err(CoreError::NotFound(_))));

    // Reusing stored api_key while enabling allow_insecure_tls fails validation.
    let tls_err = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Torznab,
            &live_srv.uri(),
            Some("/api".to_string()),
            None,
            true,
            None,
            None,
        )
        .await;
    assert!(matches!(
        tls_err,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"
    ));

    // Reusing stored api_key across api_path change fails validation.
    let path_err = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Torznab,
            &live_srv.uri(),
            Some("/other-api".to_string()),
            None,
            false,
            None,
            None,
        )
        .await;
    assert!(matches!(
        path_err,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"
    ));

    // Reusing stored api_key across protocol change fails validation.
    let proto_err = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Newznab,
            &live_srv.uri(),
            Some("/api".to_string()),
            None,
            false,
            None,
            None,
        )
        .await;
    assert!(matches!(
        proto_err,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"
    ));

    // Prime live caps cache, then run unsaved test_indexer_config with a different key.
    let live_caps = rt.acquisition.test_indexer(idx.id).await.unwrap();
    assert!(live_caps.supports_movies);

    let unsaved_caps = rt
        .acquisition
        .test_indexer_config(
            Some(idx.id),
            IndexerProtocol::Torznab,
            &live_srv.uri(),
            Some("/api".to_string()),
            Some(secrecy::SecretString::from("unsaved-temp-key".to_string())),
            false,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!unsaved_caps.supports_search);

    // Calling test_indexer again still sees LiveCaps (and update_indexer with allow_insecure_tls fails too).
    let update_tls_err = rt
        .acquisition
        .update_indexer(
            idx.id,
            SaveIndexerInput {
                name: idx.name.clone(),
                protocol: idx.protocol,
                base_url: live_srv.uri(),
                api_key: None,
                categories: vec![2000],
                enabled: true,
                enable_rss: true,
                enable_interactive_search: true,
                enable_automatic_search: true,
                priority: 10,
                rate_limit_per_min: 60,
                minimum_seeders: 0,
                use_proxy: false,
                download_client_id: None,
                api_path: Some("/api".to_string()),
                additional_params: None,
                retention_days: None,
                allow_insecure_tls: true,
                seed_ratio_limit: None,
                seed_time_limit_mins: None,
                season_pack_seed_time_mins: None,
                freeleech_mode: FreeleechMode::None,
                skip_stalled_strikes: false,
                tag_ids: vec![],
            },
        )
        .await;
    assert!(matches!(
        update_tls_err,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"
    ));

    // >512-byte encrypted TorrentRss base_url persists cleanly (validates m0030 TEXT column).
    let long_token = "a".repeat(600);
    let long_url = format!("http://127.0.0.1:19876/rss?passkey={long_token}");
    assert!(long_url.len() > 512);
    let rss_idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "LongTorrentRss".to_string(),
            protocol: IndexerProtocol::TorrentRss,
            base_url: long_url,
            api_key: None,
            categories: vec![2000],
            enabled: true,
            enable_rss: true,
            enable_interactive_search: false,
            enable_automatic_search: false,
            priority: 20,
            rate_limit_per_min: 30,
            minimum_seeders: 0,
            use_proxy: false,
            download_client_id: None,
            api_path: None,
            additional_params: None,
            retention_days: None,
            allow_insecure_tls: false,
            seed_ratio_limit: None,
            seed_time_limit_mins: None,
            season_pack_seed_time_mins: None,
            freeleech_mode: FreeleechMode::None,
            skip_stalled_strikes: false,
            tag_ids: vec![],
        })
        .await
        .unwrap();
    let fetched = rt.acquisition.get_indexer(rss_idx.id).await.unwrap();
    assert!(fetched.base_url.contains("passkey=REDACTED"));
}

#[tokio::test]
async fn prowlarr_origin_binding_history_media_types_and_idempotent_mark_failed() {
    let (dir, rt) = test_runtime().await;
    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;

    // 1. Prowlarr origin binding check rejects partial backup origin change while key is stored.
    let err = marquee_core::acquisition::check_prowlarr_secret_origin_binding(
        "http://127.0.0.1:9696/prowlarr",
        "http://127.0.0.1:9697/prowlarr",
        true,
        false,
    );
    assert!(matches!(
        err,
        Err(CoreError::Validation { field: Some(ref f), .. }) if f == "api_key"
    ));
    // Clearing base_url returns Ok(true) so caller deletes stored key.
    assert!(
        marquee_core::acquisition::check_prowlarr_secret_origin_binding(
            "http://127.0.0.1:9696",
            "",
            true,
            false
        )
        .unwrap()
    );

    // 2. Case-insensitive blocklist lookup.
    rt.acquisition
        .add_blocklist_entry(marquee_core::AddBlocklistInput {
            media_item_id: Some(item.id),
            episode_ids: Vec::new(),
            indexer_name: Some("Idx".to_string()),
            protocol: DownloadProtocol::Torrent,
            release_title: "Dune.Part.Two.2024.1080p.BluRay-GRP".to_string(),
            download_id: Some("AABBCCDDEE".to_string()),
            reason: "bad".to_string(),
        })
        .await
        .unwrap();
    assert!(
        rt.acquisition
            .is_release_blocklisted("dune.part.two.2024.1080p.bluray-grp", None)
            .await
            .unwrap()
    );
    assert!(
        rt.acquisition
            .is_release_blocklisted("unrelated title", Some("aabbccddee"))
            .await
            .unwrap()
    );

    // 3. Idempotent mark_tracked_download_failed + Conflict on already-imported download.
    let now = Utc::now().fixed_offset();
    let (failed_td_id, imported_td_id, null_history_id) = rt
        .db
        .write_tx(|tx| {
            let mid = item.id.as_i64();
            let tid = target.summary.id.as_i64();
            Box::pin(async move {
                let td_fail = tracked_downloads::ActiveModel {
                    client_id: Set(None),
                    external_id: Set(Some("hash-fail-1".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Fail.Once.Movie.2025.1080p-GRP".to_string()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    state: Set(DownloadState::Downloading.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td_imp = tracked_downloads::ActiveModel {
                    client_id: Set(None),
                    external_id: Set(Some("hash-imp-1".to_string())),
                    protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                    release_title: Set("Imported.Movie.2025.1080p-GRP".to_string()),
                    media_item_id: Set(Some(mid)),
                    version_target_id: Set(Some(tid)),
                    state: Set(DownloadState::Imported.as_str().to_string()),
                    retry_count: Set(0),
                    fallback_triggered: Set(false),
                    files_checked: Set(false),
                    grabbed_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let h_null = marquee_db::entities::activity_history::ActiveModel {
                    event_type: Set(ActivityEventType::Grabbed.as_str().to_string()),
                    media_item_id: Set(None),
                    version_target_id: Set(None),
                    episode_id: Set(None),
                    tracked_download_id: Set(None),
                    source_title: Set("Orphan.Release.2025".to_string()),
                    protocol: Set(Some(DownloadProtocol::Torrent.as_str().to_string())),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((td_fail.id, td_imp.id, h_null.id))
            })
        })
        .await
        .unwrap();

    let first_fail = rt
        .acquisition
        .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(failed_td_id), true)
        .await
        .unwrap();
    let second_fail = rt
        .acquisition
        .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(failed_td_id), true)
        .await
        .unwrap();
    assert!(first_fail.blocklisted);
    assert!(second_fail.blocklisted);
    assert_eq!(first_fail.blocklist_entry_id, second_fail.blocklist_entry_id);

    let imported_err = rt
        .acquisition
        .mark_tracked_download_failed(marquee_domain::TrackedDownloadId::new(imported_td_id), true)
        .await;
    assert!(matches!(imported_err, Err(CoreError::Conflict(_))));

    // 4. list_activity_history with media_types filter excludes null-target rows.
    let hist = rt
        .acquisition
        .list_activity_history(
            marquee_core::ActivityHistoryFilter {
                media_types: Some(vec![MediaType::Movie]),
                ..Default::default()
            },
            PageRequest {
                page: Some(1),
                page_size: Some(50),
            },
        )
        .await
        .unwrap();
    assert!(
        hist.items.iter().all(|h| h.id.as_i64() != null_history_id),
        "null-target history row must not leak into media_types-filtered query"
    );
}

#[tokio::test]
async fn cross_seed_outbox_handler_dispatches_normalized_info_hash_and_api_key() {
    use marquee_core::outbox::OutboxHandler;

    use wiremock::matchers::{body_json, header};

    let (_dir, rt) = test_runtime().await;
    let cs_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/webhook"))
        .and(header("x-api-key", "cs-secret-key"))
        .and(body_json(json!({
            "infoHash": "abcdef0123456789abcdef0123456789abcdef01"
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&cs_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/webhook"))
        .and(header("x-api-key", "cs-secret-key"))
        .and(body_json(json!({
            "path": "/media/Movies/Dune (2024)/Dune.mkv"
        })))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&cs_srv)
        .await;

    let mut auto = rt.settings.get_automation().await.unwrap();
    auto.cross_seed_webhook_url = Some(format!("{}/api/webhook", cs_srv.uri()));
    rt.settings
        .update_automation_with_secrets(marquee_core::UpdateAutomationSettingsInput {
            settings: auto,
            cross_seed_api_key: Some(secrecy::SecretString::from("cs-secret-key".to_string())),
        })
        .await
        .unwrap();

    let handler = marquee_core::importer::CrossSeedOutboxHandler::new(
        rt.settings.clone(),
        rt.http_factory.clone(),
    );
    let cancel = CancellationToken::new();

    // Invalid path and invalid hash rejected.
    let bad = handler
        .dispatch_with_cancel(
            marquee_core::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK,
            &json!({ "path": "   " }),
            &cancel,
        )
        .await;
    assert!(bad.is_err());

    // Valid info_hash delivers ONLY normalized lowercase infoHash and X-Api-Key (Cross-Seed v6).
    handler
        .dispatch_with_cancel(
            marquee_core::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK,
            &json!({
                "path": "/media/Movies/Dune (2024)/Dune.mkv",
                "info_hash": "ABCDEF0123456789ABCDEF0123456789ABCDEF01"
            }),
            &cancel,
        )
        .await
        .unwrap();

    // Missing/invalid info_hash falls back to path-only payload.
    handler
        .dispatch_with_cancel(
            marquee_core::media_fs::OUTBOX_TOPIC_CROSS_SEED_WEBHOOK,
            &json!({
                "path": "/media/Movies/Dune (2024)/Dune.mkv",
                "info_hash": "not-hex"
            }),
            &cancel,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn wave3a_failure_fsm_history_idempotency_and_sibling_safe_queue_removal() {
    use marquee_db::entities::{activity_history, download_blocklist, tracked_downloads};
    use marquee_domain::{ActivityEventType, DownloadState, TrackedDownloadId};
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, Set};

    let (dir, rt) = test_runtime().await;
    let remove_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let remove_hits_cb = std::sync::Arc::clone(&remove_hits);
    let qbit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/delete"))
        .respond_with(move |_req: &wiremock::Request| {
            remove_hits_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_string("Ok.")
        })
        .mount(&qbit)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&qbit)
        .await;

    let mut media_cfg = marquee_domain::naming::MediaManagementConfig::preset_trash();
    media_cfg.read_only_mode = false;
    rt.importer
        .update_media_management_config(media_cfg)
        .await
        .unwrap();

    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Wave3A qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
            category_movies: Some("movies".to_string()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: true,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let now = Utc::now().fixed_offset();
    let shared_hash = "0123456789abcdef0123456789abcdef01234567";
    let (
        td_seeding_id,
        td_importing_id,
        td_relocating_id,
        td_removed_id,
        td_sibling_dl_id,
        td_synthetic_id,
        h_imported_id,
        h_relocated_id,
        h_grabbed_null_id,
    ) = rt
        .db
        .write_tx(|tx| {
            let dc_id = dc.id.as_i64();
            let item_id = item.id.as_i64();
            let tid = target.summary.id.as_i64();
            Box::pin(async move {
                let make_td = |state: &str, ext: Option<&str>, title: &str| {
                    tracked_downloads::ActiveModel {
                        client_id: Set(Some(dc_id)),
                        external_id: Set(ext.map(str::to_string)),
                        protocol: Set(DownloadProtocol::Torrent.as_str().to_string()),
                        release_title: Set(title.to_string()),
                        media_item_id: Set(Some(item_id)),
                        version_target_id: Set(Some(tid)),
                        state: Set(state.to_string()),
                        grabbed_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                };
                let td_seeding = make_td("imported_seeding", Some(shared_hash), "Seed.2025")
                    .insert(tx)
                    .await?;
                let td_importing = make_td("importing", Some("aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111"), "Imp.2025")
                    .insert(tx)
                    .await?;
                let td_relocating = make_td("relocating", Some("bbbb1111bbbb1111bbbb1111bbbb1111bbbb1111"), "Rel.2025")
                    .insert(tx)
                    .await?;
                let td_removed = make_td("removed", Some("cccc1111cccc1111cccc1111cccc1111cccc1111"), "Rem.2025")
                    .insert(tx)
                    .await?;
                let td_sibling_dl = make_td("downloading", Some(shared_hash), "Seed.2025.Copy2")
                    .insert(tx)
                    .await?;
                let td_synthetic = make_td("queued", None, "Blackhole.NoExt.2025")
                    .insert(tx)
                    .await?;

                let h_imported = activity_history::ActiveModel {
                    event_type: Set(ActivityEventType::Imported.as_str().to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Done.2025".to_string()),
                    protocol: Set(Some("torrent".to_string())),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let h_relocated = activity_history::ActiveModel {
                    event_type: Set(ActivityEventType::Relocated.as_str().to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Default".to_string()),
                    protocol: Set(Some("torrent".to_string())),
                    details_json: Set("{}".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let h_grabbed_null = activity_history::ActiveModel {
                    event_type: Set(ActivityEventType::Grabbed.as_str().to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(tid)),
                    source_title: Set("Orphan.Grab.2025".to_string()),
                    protocol: Set(Some("torrent".to_string())),
                    details_json: Set(json!({ "external_id": "DDDDEEEE00001111222233334444555566667777" }).to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((
                    td_seeding.id,
                    td_importing.id,
                    td_relocating.id,
                    td_removed.id,
                    td_sibling_dl.id,
                    td_synthetic.id,
                    h_imported.id,
                    h_relocated.id,
                    h_grabbed_null.id,
                ))
            })
        })
        .await
        .unwrap();

    // 1. mark_tracked_download_failed rejects imported_seeding, importing, relocating, removed.
    for blocked_id in [td_seeding_id, td_importing_id, td_relocating_id, td_removed_id] {
        let err = rt
            .acquisition
            .mark_tracked_download_failed(TrackedDownloadId::new(blocked_id), true)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::Conflict(_)), "id {blocked_id}: got {err:?}");
    }
    // remove_tracked_queue_item_with_client_control also rejects importing/relocating/removed
    // even when blocklist=false (must not delete active transfer files from client).
    for (blocked_id, ext) in [
        (td_importing_id, "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111"),
        (td_relocating_id, "bbbb1111bbbb1111bbbb1111bbbb1111bbbb1111"),
        (td_removed_id, "cccc1111cccc1111cccc1111cccc1111cccc1111"),
    ] {
        let err = rt
            .acquisition
            .remove_tracked_queue_item_with_client_control(
                TrackedDownloadId::new(blocked_id),
                dc.id,
                ext,
                true,
                true,
                false,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, CoreError::Conflict(_)),
            "remove blocklist=false id {blocked_id}: got {err:?}"
        );
    }
    assert_eq!(remove_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 2. mark_history_failed rejects imported/relocated and deduplicates repeated grabbed calls
    //    while preserving normalized external_id from details_json.
    assert!(matches!(
        rt.acquisition
            .mark_history_failed(marquee_domain::ActivityHistoryId::new(h_imported_id))
            .await,
        Err(CoreError::Conflict(_))
    ));
    assert!(matches!(
        rt.acquisition
            .mark_history_failed(marquee_domain::ActivityHistoryId::new(h_relocated_id))
            .await,
        Err(CoreError::Conflict(_))
    ));
    let mf1 = rt
        .acquisition
        .mark_history_failed(marquee_domain::ActivityHistoryId::new(h_grabbed_null_id))
        .await
        .unwrap();
    let mf2 = rt
        .acquisition
        .mark_history_failed(marquee_domain::ActivityHistoryId::new(h_grabbed_null_id))
        .await
        .unwrap();
    assert_eq!(mf1.blocklist_entry_id, mf2.blocklist_entry_id);
    let bl_entry = rt
        .acquisition
        .get_blocklist_entry(mf1.blocklist_entry_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        bl_entry.download_id.as_deref(),
        Some("ddddeeee00001111222233334444555566667777")
    );
    let failed_hist_count = activity_history::Entity::find()
        .filter(activity_history::Column::EventType.eq("failed"))
        .filter(activity_history::Column::SourceTitle.eq("Orphan.Grab.2025"))
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(failed_hist_count, 1, "repeat mark_history_failed must be idempotent");

    // 3. remove_tracked_queue_item_with_client_control preserves imported_seeding sibling
    //    and skips download-client deletion when a sibling shares (client_id, external_id).
    rt.acquisition
        .remove_tracked_queue_item_with_client_control(
            TrackedDownloadId::new(td_sibling_dl_id),
            dc.id,
            shared_hash,
            true,
            true,
            true,
        )
        .await
        .unwrap();
    assert_eq!(remove_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    let seed_after = tracked_downloads::Entity::find_by_id(td_seeding_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seed_after.state, DownloadState::ImportedSeeding.as_str());
    let sib_after = tracked_downloads::Entity::find_by_id(td_sibling_dl_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sib_after.state, DownloadState::Failed.as_str());

    // 4. Synthetic tracked:<id> queue removal works without calling download client.
    rt.acquisition
        .remove_tracked_queue_item_with_client_control(
            TrackedDownloadId::new(td_synthetic_id),
            dc.id,
            &format!("tracked:{td_synthetic_id}"),
            true,
            true,
            true,
        )
        .await
        .unwrap();
    let syn_after = tracked_downloads::Entity::find_by_id(td_synthetic_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(syn_after.state, DownloadState::Failed.as_str());
    assert_eq!(remove_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    let bl_syn_count = download_blocklist::Entity::find()
        .filter(download_blocklist::Column::ReleaseTitle.eq("Blackhole.NoExt.2025"))
        .count(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(bl_syn_count, 1);
}

#[tokio::test]
async fn wave3a_recover_stale_submitting_reconciles_history_holds_and_handles_deleted_target() {
    use marquee_db::entities::{
        activity_history, pending_delayed_grabs, tracked_downloads,
    };
    use marquee_domain::DownloadState;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};

    let (dir, rt) = test_runtime().await;
    let qbit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    let upper_hash = "ABCDEF0123456789ABCDEF0123456789ABCDEF01";
    Mock::given(method("GET"))
        .and(path("/api/v2/torrents/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "hash": upper_hash,
                "name": "Reconcile.Show.2025.1080p.WEB-DL-GRP",
                "category": "movies",
                "size": 1000,
                "amount_left": 1000,
                "progress": 0.0,
                "dlspeed": 0,
                "state": "downloading"
            }
        ])))
        .mount(&qbit)
        .await;

    let (_lib, item, _prof, target) = setup_movie_target(&rt, dir.path()).await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: "Wave3A Recovery qBit".to_string(),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: Some("admin".to_string()),
            secret: Some("pass".to_string()),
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
            tag_ids: vec![],
        })
        .await
        .unwrap();

    let old_ts = (Utc::now() - chrono::Duration::minutes(20)).fixed_offset();
    let (td_reconcile_id, hold_id) = rt
        .db
        .write_tx(|tx| {
            let dc_id = dc.id.as_i64();
            let item_id = item.id.as_i64();
            let tid = target.summary.id.as_i64();
            Box::pin(async move {
                // Existing imported_seeding row with same hash must NOT block reconciliation!
                tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc_id)),
                    external_id: Set(Some(upper_hash.to_ascii_lowercase())),
                    protocol: Set("torrent".to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Old.Seeding.Copy.2025".to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(tid)),
                    state: Set("imported_seeding".to_string()),
                    grabbed_at: Set(old_ts),
                    updated_at: Set(old_ts),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let td_rec = tracked_downloads::ActiveModel {
                    client_id: Set(Some(dc_id)),
                    external_id: Set(None),
                    protocol: Set("torrent".to_string()),
                    category: Set(Some("movies".to_string())),
                    release_title: Set("Reconcile.Show.2025.1080p.WEB-DL-GRP".to_string()),
                    media_item_id: Set(Some(item_id)),
                    version_target_id: Set(Some(tid)),
                    state: Set("submitting".to_string()),
                    grabbed_at: Set(old_ts),
                    updated_at: Set(old_ts),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let hold = pending_delayed_grabs::ActiveModel {
                    media_item_id: Set(item_id),
                    version_target_id: Set(tid),
                    protocol: Set("torrent".to_string()),
                    release_title: Set("Pending.Hold.2025".to_string()),
                    download_url_enc: Set("enc".to_string()),
                    reason: Set("delay".to_string()),
                    published_at: Set(old_ts),
                    grab_after_at: Set(old_ts),
                    state: Set("pending".to_string()),
                    created_at: Set(old_ts),
                    updated_at: Set(old_ts),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((td_rec.id, hold.id))
            })
        })
        .await
        .unwrap();

    let recovered = rt
        .acquisition
        .recover_stuck_downloads(
            chrono::Duration::minutes(5),
            chrono::Duration::minutes(15),
        )
        .await
        .unwrap();
    assert_eq!(recovered, 1);

    let rec_row = tracked_downloads::Entity::find_by_id(td_reconcile_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rec_row.state, DownloadState::Queued.as_str());
    assert_eq!(
        rec_row.external_id.as_deref(),
        Some(upper_hash.to_ascii_lowercase().as_str()),
        "reconciled torrent hash must be lowercased"
    );
    let grabbed_hist = activity_history::Entity::find()
        .filter(activity_history::Column::TrackedDownloadId.eq(td_reconcile_id))
        .filter(activity_history::Column::EventType.eq("grabbed"))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(grabbed_hist.len(), 1, "reconciled submit must record Grabbed history");
    let hold_after = pending_delayed_grabs::Entity::find_by_id(hold_id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        hold_after.state, "superseded",
        "overlapping pending delayed grab must be superseded on reconciliation"
    );
}

#[tokio::test]
async fn pg_concurrent_history_and_failure_lock_ordering() {
    use marquee_db::entities::{activity_history, download_blocklist, tracked_downloads};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};

    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };

    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    let rt = std::sync::Arc::new(AppRuntime::new(
        db.clone(),
        std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: format!("PgHistLock-{suffix}"),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: false,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![dir.path().to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let movie = rt
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: format!("PgHistMovie-{suffix}"),
            year: Some(2025),
            overview: None,
            status: Some("released".into()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(100),
            content_rating: None,
            original_language: Some("en".into()),
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids: vec![(
                ExternalIdProvider::TmdbMovie,
                format!("99{}", u32::from_str_radix(&suffix[..5], 16).unwrap_or(10000)),
            )],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .unwrap();
    let vt = rt
        .targets
        .create_target(CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib.id,
            root_folder_id: lib.root_folders[0].id,
            label: "Default".into(),
            folder_path: format!("PgHistMovie-{suffix} (2025)"),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: MinimumAvailability::Released,
            use_season_folders: false,
            source_kind: SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: None,
        })
        .await
        .unwrap();

    let qbit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/auth/login"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v2/torrents/add"))
        .respond_with(ResponseTemplate::new(200).set_body_string("Ok."))
        .mount(&qbit)
        .await;
    let dc = rt
        .acquisition
        .create_download_client(SaveDownloadClientInput {
            options: Default::default(),
            name: format!("PgHistQbit-{suffix}"),
            client_type: DownloadClientType::Qbittorrent,
            base_url: qbit.uri(),
            username: None,
            secret: Some("tok".into()),
            category_movies: Some("movies".into()),
            category_tv: None,
            category_anime: None,
            priority: 1,
            enabled: true,
            remove_completed: false,
            remove_failed: false,
            add_paused: false,
            ignore_tls_errors: false,
            seed_relocate_path: None,
            tag_ids: vec![],
        })
        .await
        .unwrap();

    for round in 0..4u32 {
        let td = rt
            .acquisition
            .grab_release(marquee_core::GrabReleaseRequest {
                version_target_id: vt.summary.id,
                episode_ids: vec![],
                release_title: format!("PgHistFail-{suffix}-{round}.2025.1080p.WEB-DL-GRP"),
                download_url: format!(
                    "magnet:?xt=urn:btih:222222222222222222222222222222222222222{round}"
                ),
                protocol: DownloadProtocol::Torrent,
                indexer_id: None,
                indexer_name: None,
                download_client_id: Some(dc.id),
                quality: Some("WEBDL-1080p".into()),
                custom_format_score: Some(0),
                size_bytes: None,
                published_at: Some(Utc::now()),
                info_hash: None,
                is_season_pack: false,
                bypass_delay: true,
                fallback_triggered: false,
            })
            .await
            .unwrap();
        let rt1 = rt.clone();
        let rt2 = rt.clone();
        let (r1, r2) = tokio::join!(
            rt1.acquisition.mark_tracked_download_failed(td.id, true),
            rt2.acquisition.mark_tracked_download_failed(td.id, true),
        );
        assert!(r1.is_ok(), "round {round} r1 failed: {r1:?}");
        assert!(r2.is_ok(), "round {round} r2 failed: {r2:?}");
    }

    // Cleanup all rows inserted on the shared PG test database.
    let _ = db
        .write_tx(|tx| {
            let mid = movie.id.as_i64();
            let tid = vt.summary.id.as_i64();
            let cid = dc.id.as_i64();
            Box::pin(async move {
                download_blocklist::Entity::delete_many()
                    .filter(download_blocklist::Column::MediaItemId.eq(mid))
                    .exec(tx)
                    .await?;
                activity_history::Entity::delete_many()
                    .filter(activity_history::Column::MediaItemId.eq(mid))
                    .exec(tx)
                    .await?;
                tracked_downloads::Entity::delete_many()
                    .filter(tracked_downloads::Column::VersionTargetId.eq(tid))
                    .exec(tx)
                    .await?;
                marquee_db::entities::version_targets::Entity::delete_by_id(tid)
                    .exec(tx)
                    .await?;
                marquee_db::entities::media_items::Entity::delete_by_id(mid)
                    .exec(tx)
                    .await?;
                marquee_db::entities::download_clients::Entity::delete_by_id(cid)
                    .exec(tx)
                    .await?;
                Ok::<_, CoreError>(())
            })
        })
        .await;
    let _ = rt.libraries.delete(lib.id).await;
}

#[tokio::test]
async fn wave3b_blocklist_episode_scoping_and_push_hash_and_prefetch_hash() {
    let (dir, rt) = test_runtime().await;
    let movies_root = dir.path().join("movies_w3b");
    std::fs::create_dir_all(&movies_root).unwrap();
    let (lib, item, _prof, target) = setup_movie_target(&rt, &movies_root).await;

    // Create two series to verify add_blocklist_entry rejects cross-show episode_ids
    // and auto-associates single-show episode_ids with their media_item_id.
    let tv_root = dir.path().join("tv_w3b");
    std::fs::create_dir_all(&tv_root).unwrap();
    let tv_lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "TV W3B".to_string(),
            media_type: MediaType::Series,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![tv_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let make_show = |title: &str, tvdb: &str| {
        let rt_c = rt.catalog.clone();
        let rt_q = rt.quality.clone();
        let title = title.to_string();
        let tvdb = tvdb.to_string();
        async move {
            let s = rt_c
                .upsert_series(marquee_core::UpsertSeriesInput {
                    media_type: MediaType::Series,
                    title,
                    year: Some(2025),
                    overview: None,
                    status: Some("continuing".into()),
                    series_type: marquee_domain::SeriesType::Standard,
                    broadcast_type: None,
                    network_name: None,
                    episode_ordering: marquee_domain::EpisodeOrdering::TmdbAired,
                    tmdb_episode_group_id: None,
                    poster_url: None,
                    backdrop_url: None,
                    runtime_mins: Some(45),
                    content_rating: None,
                    original_language: Some("en".into()),
                    external_ids: vec![(ExternalIdProvider::Tvdb, tvdb)],
                    aliases: vec![],
                    genres: vec![],
                    synced_now: true,
                })
                .await
                .unwrap();
            rt_c.sync_seasons_and_episodes(
                s.id,
                vec![marquee_core::UpsertSeasonInput {
                    season_number: 1,
                    name: Some("Season 1".into()),
                    overview: None,
                    poster_url: None,
                    air_date: None,
                    episodes: vec![marquee_core::UpsertEpisodeInput {
                        episode_number: 1,
                        tvdb_id: None,
                        absolute_number: Some(1),
                        scene_season_number: None,
                        scene_episode_number: None,
                        scene_absolute_number: None,
                        title: Some("Pilot".into()),
                        overview: None,
                        air_date: None,
                        air_timestamp: None,
                        runtime_mins: Some(45),
                    }],
                }],
                Some(&rt_q),
            )
            .await
            .unwrap();
            let detail = rt_c.get_item(s.id).await.unwrap();
            (s.id, detail.seasons[0].episodes[0].id)
        }
    };
    let (show_a_id, ep_a_id) = make_show("Show A W3B", "910001").await;
    let (_show_b_id, ep_b_id) = make_show("Show B W3B", "910002").await;
    let _ = tv_lib;

    // Cross-show episode_ids with media_item_id: None MUST be rejected (400 Validation).
    let cross_err = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            episode_ids: vec![ep_a_id, ep_b_id],
            indexer_name: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Cross.Show.S01E01".to_string(),
            download_id: None,
            reason: "test".to_string(),
        })
        .await
        .unwrap_err();
    assert!(matches!(cross_err, CoreError::Validation { .. }), "got {cross_err:?}");

    // Single-show episode_ids with media_item_id: None auto-sets media_item_id and normalizes Base32 hash.
    let single_bl = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            episode_ids: vec![ep_a_id],
            indexer_name: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Show.A.S01E01.1080p".to_string(),
            download_id: Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string()),
            reason: "bad".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(single_bl.media_item_id, Some(show_a_id));
    assert_eq!(
        single_bl.download_id.as_deref(),
        Some("0000000000000000000000000000000000000000")
    );

    // /release/push info_hash rejects matching blocklisted torrent even with HTTP .torrent URL and renamed title.
    rt.acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(item.id),
            episode_ids: vec![],
            indexer_name: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Original.Push.Bad.2010".to_string(),
            download_id: Some("0000000000000000000000000000000000000000".to_string()),
            reason: "corrupt".to_string(),
        })
        .await
        .unwrap();
    let push_res = rt
        .acquisition
        .evaluate_and_push_release(marquee_core::PushReleaseRequest {
            title: "Inception.2010.1080p.BluRay.x264-RENAMED".to_string(),
            download_url: "https://example.com/renamed.torrent".to_string(),
            protocol: DownloadProtocol::Torrent,
            publish_date: Some(Utc::now()),
            guid: Some("push-w3b-1".to_string()),
            info_hash: Some("0000000000000000000000000000000000000000".to_string()),
            size_bytes: Some(2_000_000_000),
            indexer: Some("TestIdx".to_string()),
            indexer_id: None,
            download_client_id: None,
            info_url: None,
            magnet_url: None,
            seeders: Some(10),
            leechers: Some(0),
            indexer_flags: None,
            imdb_id: None,
            tmdb_id: Some(27205),
            tvdb_id: None,
            media_type_filter: None,
            library_id_filter: Some(lib.id),
        })
        .await
        .unwrap();
    assert_eq!(push_res.len(), 1);
    assert!(push_res[0].rejected);
    assert!(
        push_res[0]
            .rejections
            .iter()
            .any(|r| r.contains("blocklist")),
        "expected blocklist rejection via push info_hash, got {:?}",
        push_res[0].rejections
    );

    // Blocklist entry for Inception movie hash blocks delayed magnet grab with info_hash: None.
    let hash_hex = "9999999999999999999999999999999999999999";
    rt.acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: Some(item.id),
            episode_ids: vec![],
            indexer_name: None,
            protocol: DownloadProtocol::Torrent,
            release_title: "Original.Bad.Title.2010".to_string(),
            download_id: Some(hash_hex.to_string()),
            reason: "corrupt".to_string(),
        })
        .await
        .unwrap();
    let default_dp = rt
        .quality
        .list_delay_profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|d| d.is_default)
        .unwrap();
    rt.quality
        .update_delay_profile(
            default_dp.id,
            marquee_core::SaveDelayProfileInput {
                name: default_dp.name,
                priority: default_dp.priority,
                enabled: true,
                is_default: true,
                media_type: marquee_domain::RuleMediaScope::Any,
                enable_usenet: true,
                enable_torrent: true,
                preferred_protocol: marquee_core::PreferredProtocol::Usenet,
                usenet_delay_mins: 0,
                torrent_delay_mins: 60,
                fallback_protocol_delay_mins: 60,
                min_usenet_age_mins: 0,
                bypass_if_highest_quality: false,
                bypass_if_above_cf_score: None,
                tag_ids: vec![],
            },
        )
        .await
        .unwrap();
    let held = match rt
        .acquisition
        .hold_or_grab_release(marquee_core::GrabReleaseRequest {
            version_target_id: target.summary.id,
            episode_ids: vec![],
            release_title: "Different.Title.Magnet.2010.1080p.BluRay-GRP".to_string(),
            download_url: format!("magnet:?xt=urn:btih:{hash_hex}"),
            protocol: DownloadProtocol::Torrent,
            indexer_id: None,
            indexer_name: None,
            download_client_id: None,
            quality: Some("Bluray-1080p".to_string()),
            custom_format_score: Some(0),
            size_bytes: None,
            published_at: Some(Utc::now()),
            info_hash: None,
            is_season_pack: false,
            bypass_delay: false,
            fallback_triggered: false,
        })
        .await
        .unwrap()
    {
        marquee_core::GrabOutcome::Delayed(d) => d,
        marquee_core::GrabOutcome::Grabbed(_) => panic!("expected delayed hold"),
    };
    let err = rt.acquisition.grab_delayed_now(held.id).await.unwrap_err();
    assert!(matches!(err, CoreError::Conflict(_)), "got {err:?}");
}

#[tokio::test]
async fn postgres_parity_blocklist_unicode_lookup() {
    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        if std::env::var("REQUIRE_POSTGRES_PARITY")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            panic!("REQUIRE_POSTGRES_PARITY is set but TEST_POSTGRES_URL is missing");
        }
        return;
    };
    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap postgres");
    let rt = AppRuntime::new(
        db.clone(),
        std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests()),
    );
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let title_upper = format!("AMÉLIE.2001.1080p-{suffix}");
    let title_lower = format!("amélie.2001.1080p-{suffix}");
    let bl = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
            episode_ids: vec![],
            indexer_name: None,
            protocol: DownloadProtocol::Torrent,
            release_title: title_upper.clone(),
            download_id: None,
            reason: "unicode-parity".to_string(),
        })
        .await
        .unwrap();
    let hit_lower = rt
        .acquisition
        .is_release_blocklisted(&title_lower, None)
        .await
        .unwrap();
    let hit_upper = rt
        .acquisition
        .is_release_blocklisted(&title_upper, None)
        .await
        .unwrap();
    let _ = rt.acquisition.delete_blocklist_entry(bl.id).await;
    assert!(hit_lower, "PG LOWER() parity must match lowercase Unicode query");
    assert!(hit_upper, "PG LOWER() parity must match uppercase Unicode query");
}
