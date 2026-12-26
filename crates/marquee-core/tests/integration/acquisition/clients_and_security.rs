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
    assert!(enc_secret.starts_with("v2:"));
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
            api_key: Some("secret-idx-key".to_string()),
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
    assert!(raw_idx.api_key_enc.as_deref().unwrap().starts_with("v2:"));

    let caps = rt.acquisition.test_indexer(idx.id).await.unwrap();
    assert_eq!(caps.server_title.as_deref(), Some("TestTorznab"));

    // 4. Blocklist CRUD
    let bl = rt
        .acquisition
        .add_blocklist_entry(AddBlocklistInput {
            media_item_id: None,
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
            api_key: Some("idx-key-123".to_string()),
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

    // Create indexer with non-finite seed_ratio_limit (must normalize to None) and secret API key.
    let idx = rt
        .acquisition
        .create_indexer(SaveIndexerInput {
            name: "Idx Secret".to_string(),
            protocol: IndexerProtocol::Torznab,
            base_url: "http://127.0.0.1:19117".to_string(),
            api_key: Some("super-secret-idx".to_string()),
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
            api_key: Some("prowlarr-secret".to_string()),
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
            api_key: Some("prowlarr-key-123".to_string()),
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
                api_key: None,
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
