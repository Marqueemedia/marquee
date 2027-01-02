//! Media servers, notifications, outbox delivery, settings, logs, and backup/restore validation tests.

use super::*;

#[tokio::test]
async fn media_server_and_notification_crud_and_outbox_delivery() {
    let (runtime, _dir) = boot_runtime().await;
    let mock = MockServer::start().await;

    // Mock Jellyfin system info + libraries + refresh endpoint
    Mock::given(method("GET"))
        .and(path("/System/Info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ServerName": "Test Jellyfin",
            "Version": "10.10.0"
        })))
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/Library/VirtualFolders"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "ItemId": "lib-1",
                "Name": "Movies",
                "CollectionType": "movies",
                "Locations": ["/media/movies"]
            }
        ])))
        .mount(&mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/Library/Media/Updated"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&mock)
        .await;

    // Mock generic webhook notification endpoint with HMAC signature header
    Mock::given(method("POST"))
        .and(path("/hook"))
        .and(header_exists("X-Marquee-Signature-256"))
        .respond_with(ResponseTemplate::new(200))
        .expect(2) // 1 test + 1 outbox grab dispatch
        .mount(&mock)
        .await;

    // 1. Media server CRUD + test
    let srv = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Primary Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: mock.uri(),
                api_token: Some(secrecy::SecretString::from("jf-super-secret-token".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![PathMapping {
                    local_prefix: "/data/movies".to_string(),
                    remote_prefix: "/media/movies".to_string(),
                }],
            },
            None,
        )
        .await
        .expect("create media server");
    assert!(srv.has_api_token);

    let test_res = runtime
        .media_servers
        .test_connection(srv.id)
        .await
        .expect("test media server");
    assert_eq!(test_res.server_name, "Test Jellyfin");

    let refreshed_view = runtime.media_servers.get(srv.id).await.expect("get server");
    assert_eq!(refreshed_view.last_status.as_deref(), Some("ok"));
    assert_eq!(refreshed_view.server_name.as_deref(), Some("Test Jellyfin"));

    // 2. Notification channel CRUD + secret preservation on partial update + test
    let chan = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Ops Webhook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some(format!("{}/hook", mock.uri())),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig::default().with_signing_secret("hmac-secret-123")),
        })
        .await
        .expect("create notification channel");
    assert!(chan.has_signing_secret);

    // Partial update with secrets: None must preserve signing_secret
    let updated_chan = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Ops Webhook v2".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                tag_ids: vec![],
                config: ChannelPublicConfig {
                    url: Some(format!("{}/hook", mock.uri())),
                    ..Default::default()
                },
                secrets: None,
            },
        )
        .await
        .expect("update notification channel");
    assert!(updated_chan.has_signing_secret);

    runtime
        .notifications
        .test_channel(chan.id)
        .await
        .expect("test webhook channel");

    // 3. Enqueue both outbox topics and process via default_outbox_handler()
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("lib:1:/data/movies/Dune".to_string()),
                        payload: json!({
                            "path": "/data/movies/Dune",
                            "event": "import",
                        }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                        dedup_key: None,
                        payload: json!({
                            "event": "on_grab",
                            "title": "Dune (2021)",
                            "release_title": "Dune.2021.2160p.REMUX-FraMeSToR",
                            "quality": "Remux-2160p",
                        }),
                    },
                )
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("enqueue outbox");

    let handler = runtime.default_outbox_handler();
    let summary = runtime
        .outbox
        .process_batch(&*handler)
        .await
        .expect("process outbox");
    assert_eq!(summary.sent, 2);
    assert_eq!(summary.retried, 0);
}
#[tokio::test]
async fn settings_and_system_backups_and_logs() {
    let (runtime, dir) = boot_runtime().await;

    // 1. General + Automation + Metadata settings (encrypted secrets)
    let general = runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Marquee Lab".to_string(),
            public_url: "https://marquee.example.com".to_string(),
            timezone: "America/Toronto".to_string(),
            language: "en".to_string(),
            log_level: "debug".to_string(),
            analytics_enabled: false,
            ..Default::default()
        })
        .await
        .expect("update general");
    assert_eq!(general.instance_name, "Marquee Lab");

    let auto = runtime
        .settings
        .update_automation(AutomationSettings {
            rss_sync_interval_minutes: 20,
            ..Default::default()
        })
        .await
        .expect("update automation");
    assert_eq!(auto.rss_sync_interval_minutes, 20);

    let meta = runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: Default::default(),
            tmdb_api_key: Some(secrecy::SecretString::from("tmdb-secret-key".to_string())),
            tvdb_api_key: Some(secrecy::SecretString::from("tvdb-secret-key".to_string())),
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .expect("update metadata");
    assert!(meta.has_tmdb_api_key);
    assert!(meta.has_tvdb_api_key);
    assert!(!meta.has_tvdb_pin);

    // 2. System status, health, diagnostics, fs browse
    let status = runtime.system.status().await;
    assert_eq!(status.database_backend, "sqlite");

    let health = runtime.system.health().await.expect("health");
    assert!(!health.is_empty());

    let diag = runtime.system.diagnostics().await.expect("diagnostics");
    assert_eq!(diag.database_backend, "sqlite");

    let browse = runtime
        .system
        .browse_fs(Some(dir.path().to_str().unwrap()), true)
        .await
        .expect("browse_fs");
    assert!(!browse.entries.is_empty());

    // 3. Backups create/list/restore/delete (including requests.settings and encrypted quality github token)
    runtime
        .config_store
        .set_json(
            marquee_core::CONFIG_KEY_REQUESTS_SETTINGS,
            &marquee_core::RequestSettings::default(),
            1,
        )
        .await
        .expect("save requests.settings");
    runtime
        .config_store
        .set_secret(
            "settings.quality.github_token",
            &secrecy::SecretString::from("ghp_test_backup_token_12345".to_string()),
            1,
        )
        .await
        .expect("save quality github token");

    let backup = runtime
        .system
        .create_backup(Some("pre-upgrade"))
        .await
        .expect("create backup");
    assert!(backup.filename.contains("pre-upgrade"));
    assert!(backup.size_bytes > 0);

    let backups = runtime.system.list_backups().await.expect("list backups");
    assert_eq!(backups.len(), 1);

    // Overwrite general setting then restore from backup
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Changed".to_string(),
            ..Default::default()
        })
        .await
        .expect("overwrite general");

    let restored = runtime
        .system
        .restore_backup(&backup.filename)
        .await
        .expect("restore backup");
    assert!(restored.settings_restored >= 3);

    runtime
        .system
        .delete_backup(&backup.filename)
        .await
        .expect("delete backup");
    assert!(runtime.system.list_backups().await.unwrap().is_empty());

    // 4. Logs tail with URL secret redaction
    let log_dir = runtime.system.log_dir().to_path_buf();
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join("marquee.log"),
        "INFO starting up\nERROR failed fetching https://indexer.example/api?apikey=supersecret123\n",
    )
    .unwrap();
    let tail = runtime
        .system
        .tail_logs(None, 50, Some("ERROR"))
        .await
        .expect("tail logs");
    assert_eq!(tail.lines.len(), 1);
    assert!(!tail.lines[0].contains("supersecret123"));
}
#[tokio::test]
async fn system_and_settings_stage1c_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. GeneralSettings rejects embedded credentials in public_url and control chars in instance_name.
    let bad_pub = runtime
        .settings
        .update_general(GeneralSettings {
            public_url: "https://user:pass@marquee.example.com".to_string(),
            ..Default::default()
        })
        .await
        .expect_err("embedded credentials in public_url must fail");
    assert!(matches!(bad_pub, marquee_core::CoreError::Validation { .. }));

    let bad_name = runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Marquee\nEvil".to_string(),
            ..Default::default()
        })
        .await
        .expect_err("control chars in instance_name must fail");
    assert!(matches!(bad_name, marquee_core::CoreError::Validation { .. }));

    // Save valid general + encrypted auth secret so backup includes both plaintext and encrypted rows.
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Good Instance".to_string(),
            ..Default::default()
        })
        .await
        .expect("save general");
    let mut auth = runtime.settings.get_auth().await.unwrap().settings;
    auth.plex.allowed_machine_ids = vec!["  ".to_string(), " mach-1 ".to_string()];
    let saved_auth = runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: auth.clone(),
            oidc_client_secret: Some(secrecy::SecretString::from("top-secret-oidc".to_string())),
        })
        .await
        .expect("save auth");
    assert_eq!(saved_auth.settings.plex.allowed_machine_ids, vec!["mach-1"]);

    // Custom forward_auth with empty user_header rejected when enabled.
    let mut bad_fa = auth.clone();
    bad_fa.forward_auth.enabled = true;
    bad_fa.forward_auth.preset = "custom".to_string();
    bad_fa.forward_auth.user_header = "   ".to_string();
    assert!(matches!(
        runtime
            .settings
            .update_auth(UpdateAuthSettingsInput {
                settings: bad_fa,
                oidc_client_secret: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 2. Automation & Metadata validation hardening.
    assert!(matches!(
        runtime
            .settings
            .update_automation(AutomationSettings {
                max_stalled_mins: -5,
                ..Default::default()
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .settings
            .update_automation(AutomationSettings {
                protocol_preference: "invalid_proto".to_string(),
                ..Default::default()
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    assert!(matches!(
        runtime
            .settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: marquee_core::MetadataSettings {
                    default_episode_ordering: "bogus_order".to_string(),
                    ..Default::default()
                },
                tmdb_api_key: None,
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
            })
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    // 3. Concurrent `create_backup` calls within the same second produce distinct files.
    let (b1, b2) = tokio::join!(
        runtime.system.create_backup(Some("same")),
        runtime.system.create_backup(Some("same")),
    );
    let b1 = b1.expect("backup 1");
    let b2 = b2.expect("backup 2");
    assert_ne!(b1.filename, b2.filename);
    assert_eq!(runtime.system.list_backups().await.unwrap().len(), 2);

    // 4. Hardened `restore_backup_bytes` rejects unsupported schema_version, plaintext secret overwrite,
    //    and corrupt JSON for known settings keys without modifying the DB.
    let bad_schema = serde_json::to_vec(&json!({
        "schema_version": 999,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": []
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("bad-schema.json", &bad_schema)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let plaintext_secret = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": [{
            "key": "settings.auth.secrets",
            "schema_version": 1,
            "value_text": "{\"oidc_client_secret\":\"leaked\"}",
            "encrypted": false
        }]
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("plaintext-secret.json", &plaintext_secret)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));

    let corrupt_general = serde_json::to_vec(&json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": "2.0.0",
        "settings": [{
            "key": "settings.general",
            "schema_version": 1,
            "value_text": "{not valid json",
            "encrypted": false
        }]
    }))
    .unwrap();
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("corrupt-general.json", &corrupt_general)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
    // Live settings must remain untouched after rejected restores.
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Good Instance"
    );

    // 5. Valid restore round-trip works for both plaintext and encrypted settings.
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Modified".to_string(),
            ..Default::default()
        })
        .await
        .expect("modify general");
    let restored = runtime
        .system
        .restore_backup(&b1.filename)
        .await
        .expect("restore valid backup");
    assert!(restored.settings_restored >= 2);
    assert_eq!(
        runtime.settings.get_general().await.unwrap().instance_name,
        "Good Instance"
    );
}
#[tokio::test]
async fn part_3b_media_server_notification_library_and_outbox_hardening() {
    let (runtime, _dir) = boot_runtime().await;

    // 1. Media server origin-change secret guard, embedded creds rejection, and Plex token type guard.
    let bad_creds = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Bad Creds".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://user:pass@127.0.0.1:8096".to_string(),
                api_token: Some(secrecy::SecretString::from("tok".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await;
    assert!(matches!(
        bad_creds,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "base_url"
    ));

    let bad_plex_tok = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Bad Plex Token".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:8096".to_string(),
                api_token: None,
                plex_discovery_token: Some(secrecy::SecretString::from("disc-tok".to_string())),
                plex_machine_id: Some("machine-1".to_string()),
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            Some("user-1"),
        )
        .await;
    assert!(matches!(
        bad_plex_tok,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "plex_discovery_token"
    ));

    let srv = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Local Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:18096".to_string(),
                api_token: Some(secrecy::SecretString::from("jf-secret-token".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await
        .unwrap();

    // Changing origin while preserving api_token (None) must fail.
    let err_origin = runtime
        .media_servers
        .update(
            srv.id,
            SaveMediaServerInput {
                name: "Local Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://127.0.0.1:28096".to_string(),
                api_token: None,
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: false,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await;
    assert!(matches!(
        err_origin,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "api_token"
    ));

    // 2. Notification channel origin-change secret guard & public URL embedded-creds rejection.
    let bad_notif_url = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Bad URL".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some("https://user:pass@hooks.example.com/hook".to_string()),
                ..Default::default()
            },
            secrets: None,
        })
        .await;
    assert!(matches!(
        bad_notif_url,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "config.url"
    ));

    let chan = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Origin Guard Webhook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: false,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some("http://127.0.0.1:19001/hook".to_string()),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig::default().with_signing_secret("hmac-secret-xyz")),
        })
        .await
        .unwrap();

    // Changing origin while preserving signing_secret (secrets: None) must fail.
    let err_notif_origin = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Origin Guard Webhook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: false,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                tag_ids: vec![],
                config: ChannelPublicConfig {
                    url: Some("http://127.0.0.1:29001/hook".to_string()),
                    ..Default::default()
                },
                secrets: None,
            },
        )
        .await;
    assert!(matches!(
        err_notif_origin,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "secrets"
    ));

    // Explicitly clearing signing_secret via Some("") allows the origin change.
    let cleared_chan = runtime
        .notifications
        .update(
            chan.id,
            SaveNotificationChannelInput {
                name: "Origin Guard Webhook".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: false,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: false,
                on_delete: false,
                on_download_failed: true,
                on_health_issue: true,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
                tag_ids: vec![],
                config: ChannelPublicConfig {
                    url: Some("http://127.0.0.1:29001/hook".to_string()),
                    ..Default::default()
                },
                secrets: Some(ChannelSecretConfig::default().with_signing_secret("")),
            },
        )
        .await
        .unwrap();
    assert!(!cleared_chan.has_signing_secret);

    // 3. Targeted outbox retries for deleted/disabled media server & disabled notification channel succeed as no-ops.
    let srv_id_raw = srv.id.as_i64();
    let chan_id_raw = chan.id.as_i64();
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: None,
                        payload: json!({ "server_id": 999999, "event": "import", "path": "/data/x" }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: None,
                        payload: json!({ "server_id": srv_id_raw, "event": "import", "path": "/data/x" }),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                        dedup_key: None,
                        payload: json!({ "channel_id": chan_id_raw, "event": "on_grab", "title": "Test" }),
                    },
                )
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    let handler = runtime.default_outbox_handler();
    let batch = runtime.outbox.process_batch(&*handler).await.unwrap();
    assert_eq!(batch.sent, 3);
    assert_eq!(batch.retried, 0);

    // 4. LibraryService attributes invalid scan_quality_profile_id accurately.
    let bad_lib = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: "Bad Scan QP".to_string(),
            media_type: marquee_domain::MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: marquee_domain::ScanProfileMode::Explicit,
            scan_quality_profile_id: Some(marquee_domain::QualityProfileId::new(999999)),
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: marquee_domain::MonitorPreset::All,
            default_minimum_availability: marquee_domain::MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![],
            default_tag_ids: vec![],
        })
        .await;
    assert!(matches!(
        bad_lib,
        Err(marquee_core::CoreError::Validation { field: Some(ref f), .. }) if f == "scan_quality_profile_id"
    ));
}
#[tokio::test]
async fn backup_restore_semantic_validation_and_library_root_boundaries() {
    let (runtime, data_dir) = boot_runtime().await;
    let media_dir = tempfile::tempdir().unwrap();
    let movies_root = media_dir.path().join("movies");
    std::fs::create_dir_all(&movies_root).unwrap();

    // 1. LibraryService with data_dir configured rejects root, system dirs, symlinks, and data_dir overlaps.
    let lib_svc = runtime
        .libraries
        .clone()
        .with_data_dir(data_dir.path().to_path_buf());
    let valid_lib = lib_svc
        .create(CreateLibraryInput {
            name: "Bounded Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::LibraryDefault,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec![movies_root.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("sibling media dir outside data_dir must succeed");

    for bad_root in [
        "/".to_string(),
        "/etc".to_string(),
        "/proc/self".to_string(),
        data_dir.path().to_string_lossy().to_string(),
        data_dir.path().join("backups").to_string_lossy().to_string(),
        data_dir
            .path()
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string(),
    ] {
        assert!(
            matches!(
                lib_svc.add_root_folder(valid_lib.id, &bad_root, false).await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "expected root folder '{bad_root}' to be rejected"
        );
    }

    #[cfg(unix)]
    {
        let symlink_root = media_dir.path().join("sym_movies");
        std::os::unix::fs::symlink(&movies_root, &symlink_root).unwrap();
        assert!(matches!(
            lib_svc
                .add_root_folder(valid_lib.id, symlink_root.to_str().unwrap(), false)
                .await,
            Err(marquee_core::CoreError::Validation { .. })
        ));
    }

    // 2. Backup restore rejects unknown keys, plaintext prowlarr.api_key, >64 settings,
    //    lockout auth settings, unknown roles, wildcard CIDRs, bad chmod, and conflicting recycle_bin_path.
    let make_snapshot = |rows: serde_json::Value| {
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "created_at": Utc::now(),
            "marquee_version": "2.0.0",
            "settings": rows
        }))
        .unwrap()
    };

    let cases: Vec<(&str, serde_json::Value)> = vec![
        (
            "unknown-key.json",
            json!([{ "key": "arbitrary.injected", "schema_version": 1, "value_text": "x", "encrypted": false }]),
        ),
        (
            "plaintext-prowlarr.json",
            json!([{ "key": "prowlarr.api_key", "schema_version": 1, "value_text": "plain-secret", "encrypted": false }]),
        ),
        (
            "auth-lockout.json",
            json!([{ "key": "settings.auth", "schema_version": 1, "value_text": "{\"local_auth_enabled\":false,\"session_lifetime_days\":30}", "encrypted": false }]),
        ),
        (
            "auth-unknown-role.json",
            json!([{ "key": "settings.auth", "schema_version": 1, "value_text": "{\"local_auth_enabled\":true,\"session_lifetime_days\":30,\"oidc\":{\"default_role\":\"NonExistentRole\"}}", "encrypted": false }]),
        ),
        (
            "general-wildcard-cidr.json",
            json!([{ "key": "settings.general", "schema_version": 1, "value_text": "{\"instance_name\":\"Bad\",\"trusted_proxies\":[\"0.0.0.0/0\"]}", "encrypted": false }]),
        ),
        (
            "mm-bad-chmod.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": "{\"set_permissions\":true,\"chmod_folder\":\"4777\",\"chmod_file\":\"644\"}", "encrypted": false }]),
        ),
        (
            "mm-recycle-overlap-root.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": serde_json::to_string(&json!({"recycle_bin_path": movies_root.to_string_lossy()})).unwrap(), "encrypted": false }]),
        ),
        (
            "mm-recycle-in-data-dir.json",
            json!([{ "key": "media_management", "schema_version": 1, "value_text": serde_json::to_string(&json!({"recycle_bin_path": data_dir.path().join("data").join("recycle").to_string_lossy()})).unwrap(), "encrypted": false }]),
        ),
    ];

    for (fname, rows) in cases {
        let payload = make_snapshot(rows);
        assert!(
            matches!(
                runtime.system.restore_backup_bytes(fname, &payload).await,
                Err(marquee_core::CoreError::Validation { .. })
            ),
            "expected backup '{fname}' to be rejected"
        );
    }

    // Over 64 settings rejected
    let too_many: Vec<serde_json::Value> = (0..65)
        .map(|i| json!({ "key": format!("settings.k{i}"), "schema_version": 1, "value_text": "{}", "encrypted": false }))
        .collect();
    let too_many_payload = make_snapshot(serde_json::Value::Array(too_many));
    assert!(matches!(
        runtime
            .system
            .restore_backup_bytes("too-many.json", &too_many_payload)
            .await,
        Err(marquee_core::CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn silo_media_server_lifecycle_and_shared_persistent_plex_client_id() {
    use wiremock::matchers::{body_json, header};

    let (runtime, _dir) = boot_runtime().await;
    let silo_mock = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/api/v1/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "ok",
            "server_name": "Living Room Silo",
            "version": "2.4.1",
            "server_id": "silo-node-01"
        })))
        .mount(&silo_mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/libraries/capabilities"))
        .and(header("X-API-Key", "sa_admin_step3_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "realtime_monitoring": true,
            "trickplay": true
        })))
        .mount(&silo_mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v2/libraries/roots"))
        .and(header("X-API-Key", "sa_admin_step3_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [
                {
                    "library_id": "lib-movies",
                    "library_name": "Movies",
                    "media_type": "movie",
                    "path": "/silo/movies"
                },
                {
                    "library_id": "lib-tv",
                    "library_name": "TV Shows",
                    "media_type": "series",
                    "path": "/silo/tv"
                }
            ],
            "page": { "has_more": false, "next_cursor": null }
        })))
        .mount(&silo_mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/api/v2/libraries/lib-movies/refresh-metadata"))
        .and(header("X-API-Key", "sa_admin_step3_secret"))
        .and(body_json(json!({ "mode": "quick" })))
        .respond_with(
            ResponseTemplate::new(202)
                .insert_header("Location", "/api/v2/library-jobs/job-42")
                .insert_header("Retry-After", "5"),
        )
        .expect(1)
        .mount(&silo_mock)
        .await;

    // 1. Create Silo target, test connection, and verify persisted metadata & machine_id.
    let silo = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Silo Primary".to_string(),
                server_type: MediaServerType::Silo,
                base_url: silo_mock.uri(),
                api_token: Some(secrecy::SecretString::from("sa_admin_step3_secret".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![PathMapping {
                    local_prefix: "/data/movies".to_string(),
                    remote_prefix: "/silo/movies".to_string(),
                }],
            },
            None,
        )
        .await
        .expect("create Silo media server");
    assert_eq!(silo.server_type, MediaServerType::Silo);
    assert!(silo.has_api_token);

    let test_res = runtime
        .media_servers
        .test_connection(silo.id)
        .await
        .expect("test Silo connection");
    assert_eq!(test_res.server_name, "Living Room Silo");
    assert_eq!(test_res.server_version, "2.4.1");
    assert_eq!(test_res.libraries.len(), 2);

    let persisted = runtime
        .media_servers
        .get(silo.id)
        .await
        .expect("reload Silo view");
    assert_eq!(persisted.last_status.as_deref(), Some("ok"));
    assert_eq!(persisted.server_name.as_deref(), Some("Living Room Silo"));
    assert_eq!(persisted.server_version.as_deref(), Some("2.4.1"));

    // 2. Dispatch outbox media server refresh and verify Silo receives targeted mode="quick" 202.
    runtime
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("silo:import:/data/movies/Dune".to_string()),
                        payload: json!({
                            "path": "/data/movies/Dune (2021)/Dune.mkv",
                            "event": "import",
                        }),
                    },
                )
                .await?;
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .expect("enqueue Silo refresh outbox event");

    let handler = runtime.default_outbox_handler();
    let summary = runtime
        .outbox
        .process_batch(&*handler)
        .await
        .expect("dispatch Silo refresh outbox");
    assert_eq!(summary.sent, 1);
    assert_eq!(summary.retried, 0);

    runtime
        .media_servers
        .delete(silo.id)
        .await
        .expect("delete Silo media server");

    // 3. Verify MediaServerService and ExternalAuthService share ONE persisted auth.plex_client_id.
    let expected_client_id = runtime
        .config_store
        .get_or_create_instance_client_id()
        .await
        .expect("get persisted instance client id");

    let plex_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v2/pins"))
        .and(header("X-Plex-Client-Identifier", expected_client_id.as_str()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 9191,
            "code": "ABCD",
            "expiresIn": 1800
        })))
        .expect(2)
        .mount(&plex_mock)
        .await;

    let mut auth_cfg = runtime.settings.get_auth().await.expect("get auth").settings;
    auth_cfg.plex.enabled = true;
    runtime
        .settings
        .update_auth(marquee_core::UpdateAuthSettingsInput {
            settings: auth_cfg,
            oidc_client_secret: None,
        })
        .await
        .expect("enable Plex auth");

    let ms_with_mock = runtime
        .media_servers
        .clone()
        .with_plex_api_base(plex_mock.uri());
    let ext_with_mock = runtime
        .external_auth
        .clone()
        .with_plex_api_base(plex_mock.uri());

    let disc_pin = ms_with_mock
        .create_plex_pin("user-1")
        .await
        .expect("discovery pin uses shared persisted client_id");
    assert_eq!(disc_pin.pin_id, 9191);

    let login_pin = ext_with_mock
        .plex_start()
        .await
        .expect("external auth pin uses shared persisted client_id");
    assert_eq!(login_pin.pin_id, 9191);
}

#[tokio::test]
async fn full_multi_subsystem_backup_restore_and_secret_key_rotation() {
    Box::pin(async {
    let (runtime, _dir) = boot_runtime().await;
    let runtime = Box::new(runtime);
    let (admin, _) = runtime
        .auth
        .initial_setup(
            marquee_core::SetupRequest {
                username: "rotadmin".to_string(),
                email: Some("rot@example.test".to_string()),
                password: secrecy::SecretString::from("RotationPass123!".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("seed admin for rotation test");

    // 1. Seed settings across all major subsystems + encrypted secrets across multiple tables.
    runtime
        .settings
        .update_general(GeneralSettings {
            instance_name: "Backup Roundtrip Lab".to_string(),
            public_url: "https://marquee.roundtrip.test".to_string(),
            timezone: "UTC".to_string(),
            language: "en".to_string(),
            log_level: "info".to_string(),
            analytics_enabled: false,
            ..Default::default()
        })
        .await
        .expect("general");
    runtime
        .settings
        .update_automation(AutomationSettings {
            rss_sync_interval_minutes: 30,
            ..Default::default()
        })
        .await
        .expect("automation");
    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: marquee_core::MetadataSettings {
                trakt_client_id: "trakt-backup-cid-1".to_string(),
                ..Default::default()
            },
            tmdb_api_key: Some(secrecy::SecretString::from("tmdb-backup-key-1".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: Some(secrecy::SecretString::from("mdblist-backup-key-1".to_string())),
            trakt_client_secret: Some(secrecy::SecretString::from("trakt-backup-secret-1".to_string())),
        })
        .await
        .expect("metadata");
    // Seed an encrypted Trakt user_watchlist_links row (uses `:oauth_token` AAD) and a Trakt
    // import list secret so rotate_database_secret_key verifies both Trakt encryption paths.
    {
        use marquee_db::entities::user_watchlist_links;
        use sea_orm::{ActiveModelTrait, Set};
        let now = chrono::Utc::now().fixed_offset();
        let aad = format!("user_watchlist_links:{}:trakt:oauth_token", admin.user_id);
        let enc = runtime
            .secret_key
            .encrypt_with_aad(
                r#"{"access_token":"trakt-at-rot","refresh_token":"trakt-rt-rot","expires_in":86400,"created_at":1900000000}"#,
                aad.as_bytes(),
            )
            .expect("encrypt trakt link token");
        runtime
            .db
            .write_tx(|tx| {
                let uid = admin.user_id.to_string();
                let enc = enc.clone();
                Box::pin(async move {
                    user_watchlist_links::ActiveModel {
                        user_id: Set(uid),
                        provider: Set("trakt".to_string()),
                        external_subject: Set("trakt-rot-user".to_string()),
                        external_username: Set(Some("trakt_rot".to_string())),
                        api_key_enc: Set(enc),
                        auto_request_enabled: Set(false),
                        token_stale: Set(false),
                        metadata_json: Set(None),
                        token_updated_at: Set(Some(now)),
                        last_synced_at: Set(None),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<(), marquee_core::CoreError>(())
                })
            })
            .await
            .expect("seed trakt watchlist link");
    }
    let trakt_list = runtime
        .import_lists
        .create(marquee_core::CreateImportListInput {
            sync_level: Default::default(),
            name: "Rotation Trakt List".to_string(),
            provider: marquee_domain::ImportListProviderType::Trakt,
            enabled: true,
            action: marquee_domain::ImportListAction::BrowseOnly,
            media_filter: marquee_domain::ImportListMediaFilter::All,
            config: serde_json::json!({
                "list_kind": "chart",
                "chart": "trending",
                "media_scope": "all",
                "limit": 25
            }),
            secret_override: Some(secrecy::SecretString::from("trakt-list-secret-rot".to_string())),
            trakt_oauth_grant_id: None,
            oauth_grant_id: None,
            show_on_discover: false,
            shared_with_users: false,
            discover_sort_order: 0,
            target_library_id: None,
            quality_profile_id: None,
            root_folder_id: None,
            monitored: true,
            search_on_add: false,
            min_rating: None,
            min_year: None,
            max_items_per_sync: 25,
            sync_interval_minutes: 360,
            request_user_id: None,
            tag_ids: vec![],
        })
        .await
        .expect("create trakt import list");
    let _plex_cid = runtime
        .config_store
        .get_or_create_instance_client_id()
        .await
        .expect("plex client id");
    runtime
        .requests
        .update_settings(marquee_core::UpdateRequestSettingsInput {
            enabled: Some(true),
            movie_limit: Some(5),
            movie_window_days: Some(7),
            tv_limit: Some(5),
            tv_window_days: Some(7),
            tv_quota_mode: None,
            allow_requester_note: Some(true),
            auto_search_on_approve: Some(true),
        })
        .await
        .expect("requests settings");
    runtime
        .watchlist
        .update_settings(marquee_core::UpdateWatchlistSettingsInput {
            plex_watchlist_sync_enabled: Some(true),
            plex_watchlist_sync_interval_secs: Some(1800),
        })
        .await
        .expect("watchlist settings");
    runtime
        .quality
        .set_quality_github_token(Some(&secrecy::SecretString::from(
            "ghp_backup_rotation_token".to_string(),
        )))
        .await
        .expect("quality github token");

    let ms = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Rotation Silo".to_string(),
                server_type: MediaServerType::Silo,
                base_url: "http://silo.local:8090".to_string(),
                api_token: Some(secrecy::SecretString::from("sa_rotate_me_123".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![],
                path_mappings: vec![],
            },
            None,
        )
        .await
        .expect("create silo");
    let ch = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Rotation Webhook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: true,
            on_health_issue: true,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some("https://hooks.example.test/rotate".to_string()),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig::default().with_signing_secret("hmac-rotate-secret")),
        })
        .await
        .expect("create notification");

    // 2. Full backup -> restore round-trip must pass cleanly with zero descriptor drift.
    let backup = runtime
        .system
        .create_backup(Some("multi-subsystem"))
        .await
        .expect("create multi-subsystem backup");
    let restored = runtime
        .system
        .restore_backup(&backup.filename)
        .await
        .expect("restore multi-subsystem backup");
    assert!(restored.settings_restored >= 6);

    // 3. Seed an encrypted subtitle_providers row to verify key rotation coverage for Wave S1.
    let sub_prov_id = {
        use marquee_db::entities::subtitle_providers;
        use sea_orm::{ActiveModelTrait, Set};
        let now = chrono::Utc::now().fixed_offset();
        let inserted = runtime
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    subtitle_providers::ActiveModel {
                        name: Set("Rotation OpenSubtitles".to_string()),
                        provider_type: Set("opensubtitles".to_string()),
                        enabled: Set(true),
                        priority: Set(10),
                        base_url: Set("https://api.opensubtitles.com/api/v1".to_string()),
                        config_json: Set("{}".to_string()),
                        secret_enc: Set(None),
                        allow_insecure_tls: Set(false),
                        consecutive_failures: Set(0),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                })
            })
            .await
            .expect("insert subtitle provider");
        let aad = marquee_core::aad_subtitle_provider(inserted.id);
        let enc = runtime
            .secret_key
            .encrypt_with_aad("os-api-key-rotate-me", &aad)
            .expect("encrypt subtitle provider secret");
        runtime
            .db
            .write_tx(|tx| {
                let inserted = inserted.clone();
                Box::pin(async move {
                    let mut am: subtitle_providers::ActiveModel = inserted.into();
                    am.secret_enc = Set(Some(enc));
                    am.update(tx).await
                })
            })
            .await
            .expect("store encrypted subtitle provider secret");
        inserted.id
    };

    // 3b. Seed encrypted mobile push device & live activity rows to verify Wave M2 key rotation.
    let (push_dev_id, live_act_id) = {
        use marquee_db::entities::{
            libraries, media_items, root_folders, sessions, user_live_activities,
            user_push_devices, version_targets,
        };
        use sea_orm::{ActiveModelTrait, Set};
        let now = chrono::Utc::now().fixed_offset();
        let uid = admin.user_id.to_string();
        let sid = uuid::Uuid::new_v4().to_string();
        let sk = runtime.secret_key.clone();
        runtime
            .db
            .write_tx(|tx| {
                let uid = uid.clone();
                let sid = sid.clone();
                let sk = sk.clone();
                Box::pin(async move {
                    sessions::ActiveModel {
                        id: Set(sid.clone()),
                        user_id: Set(uid.clone()),
                        token_hash: Set(format!("rot_tok_{sid}")),
                        client_kind: Set("mobile_ios".to_string()),
                        expires_at: Set(now + chrono::Duration::hours(24)),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let lib = libraries::ActiveModel {
                        name: Set("Rot Movies".to_string()),
                        media_type: Set("movie".to_string()),
                        default_monitor_preset: Set("all".to_string()),
                        default_minimum_availability: Set("released".to_string()),
                        default_use_season_folders: Set(false),
                        monitor_on_scan: Set(false),
                        enabled: Set(true),
                        is_default: Set(false),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf = root_folders::ActiveModel {
                        library_id: Set(lib.id),
                        path: Set("/media/rot-movies".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let item = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Rotation Film".to_string()),
                        sort_title: Set("rotation film".to_string()),
                        status: Set("released".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let target = version_targets::ActiveModel {
                        media_item_id: Set(item.id),
                        library_id: Set(lib.id),
                        root_folder_id: Set(rf.id),
                        label: Set("1080p".to_string()),
                        folder_path: Set("Rotation Film".to_string()),
                        monitored: Set(true),
                        monitor_preset: Set("all".to_string()),
                        monitor_new_items: Set("all".to_string()),
                        minimum_availability: Set("released".to_string()),
                        use_season_folders: Set(false),
                        source_kind: Set("manual".to_string()),
                        routing_mode: Set("pinned".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dev = user_push_devices::ActiveModel {
                        user_id: Set(uid.clone()),
                        session_id: Set(sid),
                        platform: Set("ios".to_string()),
                        transport: Set("relay".to_string()),
                        push_provider: Set("apns".to_string()),
                        apns_environment: Set("production".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let dev_aad = marquee_core::aad_mobile_push_device(dev.id);
                    let mut dev_am: user_push_devices::ActiveModel = dev.into();
                    dev_am.endpoint_or_token_enc =
                        Set(Some(sk.encrypt_with_aad("aabbccdd", &dev_aad)?));
                    dev_am.e2e_auth_secret_enc =
                        Set(Some(sk.encrypt_with_aad("auth-secret-rot", &dev_aad)?));
                    let dev = dev_am.update(tx).await?;
                    let la = user_live_activities::ActiveModel {
                        user_id: Set(uid),
                        device_id: Set(dev.id),
                        version_target_id: Set(target.id),
                        push_token_enc: Set(String::new()),
                        expires_at: Set(now + chrono::Duration::hours(6)),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let la_aad = marquee_core::aad_mobile_live_activity(la.id);
                    let mut la_am: user_live_activities::ActiveModel = la.into();
                    la_am.push_token_enc =
                        Set(sk.encrypt_with_aad("live-tok-rot", &la_aad)?);
                    let la = la_am.update(tx).await?;
                    Ok::<_, marquee_core::CoreError>((dev.id, la.id))
                })
            })
            .await
            .expect("seed mobile push rows for key rotation")
    };

    // 3d. Activity monitor row encrypted with per-row AAD for rotation coverage.
    let am_view = runtime
        .activity_monitors
        .create(marquee_core::SaveActivityMonitorInput {
            name: "Rot Tracearr".to_string(),
            monitor_type: marquee_domain::ActivityMonitorType::Tracearr,
            base_url: "http://127.0.0.1:3000".to_string(),
            api_token: Some(secrecy::SecretString::from("tracearr-rot-secret".to_string())),
            allow_insecure_tls: false,
            enabled: true,
        })
        .await
        .expect("seed activity monitor for key rotation");

    // 4. Atomic secret key rotation from old_key -> new_key; verify fresh runtime with ONLY new_key decrypts everything.
    let new_key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let rot = marquee_core::rotate_database_secret_key(
        &runtime.db,
        &runtime.secret_key,
        &new_key,
    )
    .await
    .expect("rotate database secret key");
    assert!(rot.settings >= 2);
    assert_eq!(rot.media_servers, 1);
    assert_eq!(rot.notification_channels, 1);
    assert_eq!(rot.user_watchlist_links, 1);
    assert_eq!(rot.import_lists, 1);
    assert_eq!(rot.subtitle_providers, 1);
    assert_eq!(rot.user_push_devices, 1);
    assert_eq!(rot.user_live_activities, 1);
    assert_eq!(rot.activity_monitors, 1);

    let rotated_runtime = Box::new(AppRuntime::new(runtime.db.clone(), new_key));
    let meta = rotated_runtime
        .settings
        .get_metadata()
        .await
        .expect("decrypt metadata secrets with new key");
    assert!(meta.has_tmdb_api_key);
    assert!(meta.has_mdblist_api_key);
    assert!(meta.has_trakt_client_secret);
    let rotated_trakt_status = rotated_runtime
        .watchlist
        .get_trakt_link_status(admin.user_id)
        .await
        .expect("read rotated trakt link status");
    assert!(rotated_trakt_status.linked);
    let rotated_list = rotated_runtime
        .import_lists
        .get(trakt_list.id)
        .await
        .expect("read rotated trakt import list");
    assert!(rotated_list.has_secret_override);
    assert!(rotated_runtime.quality.has_quality_github_token().await.unwrap());
    let ms_view = rotated_runtime.media_servers.get(ms.id).await.unwrap();
    assert!(ms_view.has_api_token);
    let ch_view = rotated_runtime.notifications.get(ch.id).await.unwrap();
    assert!(ch_view.has_signing_secret);
    {
        use marquee_db::entities::subtitle_providers;
        use sea_orm::EntityTrait;
        use secrecy::ExposeSecret;
        let sp = subtitle_providers::Entity::find_by_id(sub_prov_id)
            .one(rotated_runtime.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        let aad = marquee_core::aad_subtitle_provider(sub_prov_id);
        let decrypted = rotated_runtime
            .secret_key
            .decrypt_with_aad(sp.secret_enc.as_deref().unwrap(), &aad)
            .expect("decrypt rotated subtitle provider secret");
        assert_eq!(decrypted.expose_secret(), "os-api-key-rotate-me");
    }
    {
        use marquee_db::entities::{user_live_activities, user_push_devices};
        use sea_orm::EntityTrait;
        use secrecy::ExposeSecret;
        let dev = user_push_devices::Entity::find_by_id(push_dev_id)
            .one(rotated_runtime.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        let dev_aad = marquee_core::aad_mobile_push_device(push_dev_id);
        assert_eq!(
            rotated_runtime
                .secret_key
                .decrypt_with_aad(dev.endpoint_or_token_enc.as_deref().unwrap(), &dev_aad)
                .unwrap()
                .expose_secret(),
            "aabbccdd"
        );
        assert_eq!(
            rotated_runtime
                .secret_key
                .decrypt_with_aad(dev.e2e_auth_secret_enc.as_deref().unwrap(), &dev_aad)
                .unwrap()
                .expose_secret(),
            "auth-secret-rot"
        );
        let la = user_live_activities::Entity::find_by_id(live_act_id)
            .one(rotated_runtime.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        let la_aad = marquee_core::aad_mobile_live_activity(live_act_id);
        assert_eq!(
            rotated_runtime
                .secret_key
                .decrypt_with_aad(&la.push_token_enc, &la_aad)
                .unwrap()
                .expose_secret(),
            "live-tok-rot"
        );
    }
    {
        use marquee_db::entities::activity_monitors;
        use sea_orm::EntityTrait;
        use secrecy::ExposeSecret;
        let am_row = activity_monitors::Entity::find_by_id(am_view.id.as_i64())
            .one(rotated_runtime.db.read().conn())
            .await
            .unwrap()
            .unwrap();
        let am_aad = marquee_core::aad_activity_monitor_token(am_view.id.as_i64());
        assert_eq!(
            rotated_runtime
                .secret_key
                .decrypt_with_aad(&am_row.api_token_enc, &am_aad)
                .expect("decrypt rotated activity monitor token")
                .expose_secret(),
            "tracearr-rot-secret"
        );
    }
    })
    .await;
}

#[tokio::test]
async fn plex_discovery_aad_rotation_and_backup_previous_key_reencryption() {
    use marquee_core::{MetadataSettings, SecretKey, UpdateMetadataSettingsInput};
    use marquee_db::entities::settings;
    use sea_orm::{EntityTrait, Set};
    use secrecy::ExposeSecret;

    let (runtime, dir) = boot_runtime().await;
    let runtime = Box::new(runtime);
    let data_dir = dir.path().join("data");
    let old_key = runtime.secret_key.clone();

    // 1. Finding #5: Seed `auth.plex.discovery_token_enc` using the LEGACY plural AAD
    //    `settings:auth.plex.discovery_token_enc` plus machine/client IDs, and verify:
    //    (a) JSON backup excludes all 3 ephemeral discovery keys and restores cleanly,
    //    (b) `rotate_database_secret_key` migrates legacy AAD -> canonical `setting:` AAD under `new_key`.
    let legacy_enc = old_key
        .encrypt_with_aad("plex-disc-secret-123", b"settings:auth.plex.discovery_token_enc")
        .unwrap();
    let now = chrono::Utc::now();
    runtime
        .db
        .write_tx(|tx| {
            let legacy_enc = legacy_enc.clone();
            Box::pin(async move {
                for (k, v, enc) in [
                    ("auth.plex.discovery_token_enc", legacy_enc, true),
                    ("auth.plex.discovery_machine_id", "machine-abc".to_string(), false),
                    ("auth.plex.discovery_client_id", "client-xyz".to_string(), false),
                ] {
                    settings::Entity::insert(settings::ActiveModel {
                        key: Set(k.to_string()),
                        schema_version: Set(1),
                        value_text: Set(v),
                        encrypted: Set(enc),
                        updated_at: Set(now.into()),
                    })
                    .exec(tx)
                    .await?;
                }
                Ok::<(), marquee_core::CoreError>(())
            })
        })
        .await
        .unwrap();

    // Also persist a secret setting under `old_key` to test Finding #12 backup re-encryption.
    runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings::default(),
            tmdb_api_key: Some(secrecy::SecretString::from("tmdb-key-before-rotation".to_string())),
            tvdb_api_key: None,
            tvdb_pin: None,
            mdblist_api_key: None,
            trakt_client_secret: None,
        })
        .await
        .unwrap();

    let backup = runtime
        .system
        .create_backup(Some("plex-disc-and-prev-key"))
        .await
        .expect("backup must succeed with auth.plex.discovery_* present");

    // Rotate DB secret key from old_key -> new_key; legacy Plex discovery AAD must rotate cleanly.
    let new_key_raw = SecretKey::ephemeral_for_tests();
    let new_key = std::sync::Arc::new(new_key_raw.clone());
    let rot = Box::pin(marquee_core::rotate_database_secret_key(
        &runtime.db,
        &old_key,
        &new_key,
    ))
    .await
    .expect("rotate_database_secret_key must handle legacy Plex discovery AAD");
    assert!(rot.settings >= 2);

    let rotated_row = settings::Entity::find_by_id("auth.plex.discovery_token_enc")
        .one(runtime.db.read().conn())
        .await
        .unwrap()
        .expect("discovery token row still present");
    let decrypted = new_key
        .decrypt_with_aad(&rotated_row.value_text, b"setting:auth.plex.discovery_token_enc")
        .expect("rotated discovery token must decrypt with new_key + canonical setting: AAD");
    assert_eq!(decrypted.expose_secret(), "plex-disc-secret-123");

    // 2. Finding #12: Restore the `old_key`-encrypted backup onto a runtime running with
    //    `primary = new_key, previous = old_key`. Restore must re-encrypt restored secrets under
    //    the active primary `new_key` so dropping `previous` later STILL decrypts them!
    let db = runtime.db.clone();
    let http_factory = runtime.http_factory.clone();
    drop(runtime);
    let dual_key = std::sync::Arc::new(new_key_raw.clone().with_previous((*old_key).clone()));
    let backup_filename = backup.filename.clone();
    let restored_count = {
        let db = db.clone();
        let http_factory = http_factory.clone();
        let data_dir = data_dir.clone();
        Box::pin(async move {
            let dual_runtime = Box::new(AppRuntime::with_options(
                db,
                dual_key.clone(),
                dual_key.source,
                http_factory,
                data_dir,
            ));
            let restored = dual_runtime
                .system
                .restore_backup(&backup_filename)
                .await
                .expect("restore old_key backup with previous key configured");
            restored.settings_restored
        })
        .await
    };
    assert!(restored_count >= 1);

    // Now boot a runtime with ONLY `new_key` (NO `previous` key!) and verify metadata secrets decrypt.
    let has_tmdb = Box::pin(async move {
        let primary_only_runtime = Box::new(AppRuntime::with_options(
            db,
            new_key.clone(),
            new_key.source,
            http_factory,
            data_dir,
        ));
        let meta = primary_only_runtime
            .settings
            .get_metadata()
            .await
            .expect("restored backup secrets must have been re-encrypted under primary new_key");
        meta.has_tmdb_api_key
    })
    .await;
    assert!(has_tmdb);
}

#[tokio::test]
async fn phase0_notification_and_media_server_tag_scoping_and_tag_usages() {
    let (runtime, _dir) = boot_runtime().await;
    let tag = runtime.tags.create("4k-alerts").await.unwrap();

    let srv = runtime
        .media_servers
        .create(
            SaveMediaServerInput {
                name: "Tagged Jellyfin".to_string(),
                server_type: MediaServerType::Jellyfin,
                base_url: "http://jf-tag.local:8096".to_string(),
                api_token: Some(secrecy::SecretString::from("tok".to_string())),
                plex_discovery_token: None,
                plex_machine_id: None,
                allow_insecure_tls: false,
                enabled: true,
                notify_on_import: true,
                notify_on_upgrade: true,
                notify_on_rename: true,
                notify_on_delete: true,
                tag_ids: vec![tag.id],
                path_mappings: vec![],
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(srv.tag_ids, vec![tag.id]);

    let ch = runtime
        .notifications
        .create(SaveNotificationChannelInput {
            name: "Tagged Hook".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: true,
            on_import: true,
            on_upgrade: true,
            on_rename: false,
            on_delete: false,
            on_download_failed: false,
            on_health_issue: false,
            on_request_pending: false,
            on_request_approved: false,
            on_request_declined: false,
            on_request_available: false,
            on_issue_created: false,
            on_issue_resolved: false,
            tag_ids: vec![tag.id],
            config: ChannelPublicConfig {
                url: Some("https://hooks.example.test/tagged".to_string()),
                ..Default::default()
            },
            secrets: None,
        })
        .await
        .unwrap();
    assert_eq!(ch.tag_ids, vec![tag.id]);

    let tags = runtime.tags.list().await.unwrap();
    let t = tags.iter().find(|x| x.id == tag.id).unwrap();
    assert_eq!(t.media_servers, 1);
    assert_eq!(t.notification_channels, 1);
    assert_eq!(t.total_usages, 2);
    assert!(t.has_admin_usages());
}

#[tokio::test]
async fn pg_concurrent_backup_restore_and_settings_lock_ordering() {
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
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = std::sync::Arc::new(marquee_core::AppRuntime::new(db, key));

    let email_json = serde_json::to_string(&marquee_core::EmailSettings::default()).unwrap();
    let auto_json = serde_json::to_string(&AutomationSettings::default()).unwrap();
    let snap_ab = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "created_at": chrono::Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [
            { "key": "settings.email", "schema_version": 1, "encrypted": false, "value_text": email_json },
            { "key": "settings.automation", "schema_version": 1, "encrypted": false, "value_text": auto_json }
        ]
    }))
    .unwrap();
    let snap_ba = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "created_at": chrono::Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [
            { "key": "settings.automation", "schema_version": 1, "encrypted": false, "value_text": auto_json },
            { "key": "settings.email", "schema_version": 1, "encrypted": false, "value_text": email_json }
        ]
    }))
    .unwrap();

    for _ in 0..5 {
        let rt1 = runtime.clone();
        let bytes1 = snap_ab.clone();
        let t1 = tokio::spawn(async move {
            rt1.system
                .restore_backup_bytes("ab.json", &bytes1)
                .await
        });
        let rt2 = runtime.clone();
        let bytes2 = snap_ba.clone();
        let t2 = tokio::spawn(async move {
            rt2.system
                .restore_backup_bytes("ba.json", &bytes2)
                .await
        });
        let rt3 = runtime.clone();
        let t3 = tokio::spawn(async move {
            rt3.settings
                .update_email(marquee_core::UpdateEmailSettingsInput {
                    settings: marquee_core::EmailSettings::default(),
                    username: None,
                    password: None,
                })
                .await
        });
        let (r1, r2, r3) = tokio::join!(t1, t2, t3);
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        let r3 = r3.unwrap();
        assert!(r1.is_ok(), "restore ab must not deadlock: {r1:?}");
        assert!(r2.is_ok(), "restore ba must not deadlock: {r2:?}");
        assert!(r3.is_ok(), "update_email must not deadlock: {r3:?}");
    }
}

#[tokio::test]
async fn pg_concurrent_series_refresh_and_merge_lock_ordering() {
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
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = std::sync::Arc::new(marquee_core::AppRuntime::new(db, key));

    let tag = uuid::Uuid::new_v4().simple().to_string();
    let show_a = runtime
        .catalog
        .upsert_series(marquee_core::UpsertSeriesInput {
            media_type: marquee_domain::MediaType::Series,
            title: format!("PG Lock Show A {tag}"),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: Some(format!("https://img.example.com/a-{tag}.jpg")),
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: marquee_domain::SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: marquee_domain::EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(
                marquee_domain::ExternalIdProvider::TmdbTv,
                format!("810{}", &tag[..6]),
            )],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert show_a");
    let show_b = runtime
        .catalog
        .upsert_series(marquee_core::UpsertSeriesInput {
            media_type: marquee_domain::MediaType::Series,
            title: format!("PG Lock Show B {tag}"),
            year: Some(2024),
            overview: None,
            status: Some("continuing".to_string()),
            poster_url: Some(format!("https://img.example.com/b-{tag}.jpg")),
            backdrop_url: None,
            runtime_mins: Some(45),
            content_rating: None,
            original_language: Some("en".to_string()),
            series_type: marquee_domain::SeriesType::Standard,
            broadcast_type: None,
            network_name: None,
            episode_ordering: marquee_domain::EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids: vec![(
                marquee_domain::ExternalIdProvider::TmdbTv,
                format!("820{}", &tag[..6]),
            )],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert show_b");

    let mk_seasons = |ep_count: i32, poster_suffix: &str| {
        vec![marquee_core::UpsertSeasonInput {
            season_number: 1,
            name: Some("Season 1".to_string()),
            overview: None,
            poster_url: Some(format!("https://img.example.com/s1-{poster_suffix}.jpg")),
            air_date: Some("2024-01-01".to_string()),
            episodes: (1..=ep_count)
                .map(|n| marquee_core::UpsertEpisodeInput {
                    episode_number: n,
                    tvdb_id: None,
                    absolute_number: Some(n),
                    scene_season_number: None,
                    scene_episode_number: None,
                    scene_absolute_number: None,
                    title: Some(format!("Episode {n}")),
                    overview: None,
                    air_date: Some(format!("2024-01-{n:02}")),
                    air_timestamp: None,
                    runtime_mins: Some(45),
                })
                .collect(),
        }]
    };

    for i in 0..4 {
        let rt1 = runtime.clone();
        let rt2 = runtime.clone();
        let rt3 = runtime.clone();
        let id_a = show_a.id;
        let id_b = show_b.id;
        let s1 = mk_seasons(3, &format!("{tag}-{i}-a"));
        let s2 = mk_seasons(4, &format!("{tag}-{i}-b"));
        let poster_upd = format!("https://img.example.com/upd-{tag}-{i}.jpg");

        let t1 = tokio::spawn(async move {
            rt1.catalog
                .sync_seasons_and_episodes(id_a, s1, Some(&rt1.quality))
                .await
        });
        let t2 = tokio::spawn(async move {
            rt2.catalog
                .update_media_item(
                    id_a,
                    marquee_core::UpdateMediaItemInput {
                        poster_url: Some(Some(poster_upd)),
                        ..Default::default()
                    },
                )
                .await
        });
        let t3 = tokio::spawn(async move {
            rt3.catalog
                .sync_seasons_and_episodes(id_b, s2, Some(&rt3.quality))
                .await
        });
        let (r1, r2, r3) = tokio::join!(t1, t2, t3);
        assert!(r1.unwrap().is_ok(), "sync_seasons_and_episodes(a) must not deadlock");
        assert!(r2.unwrap().is_ok(), "update_media_item(a) must not deadlock");
        assert!(r3.unwrap().is_ok(), "sync_seasons_and_episodes(b) must not deadlock");
    }
}

#[tokio::test]
async fn pg_concurrent_library_delete_and_target_relocate_lock_ordering() {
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
    assert_eq!(db.engine(), marquee_db::DbEngine::Postgres);
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = std::sync::Arc::new(marquee_core::AppRuntime::new(db, key));

    let tmp = tempfile::tempdir().unwrap();
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let root_a = tmp.path().join(format!("lib_a_{tag}"));
    let root_b = tmp.path().join(format!("lib_b_{tag}"));
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();

    let lib_a = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: format!("PG Lock Lib A {tag}"),
            media_type: marquee_domain::MediaType::Movie,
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
            root_folders: vec![root_a.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create lib_a");
    let lib_b = runtime
        .libraries
        .create(marquee_core::CreateLibraryInput {
            name: format!("PG Lock Lib B {tag}"),
            media_type: marquee_domain::MediaType::Movie,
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
            root_folders: vec![root_b.to_string_lossy().to_string()],
            default_tag_ids: vec![],
        })
        .await
        .expect("create lib_b");

    let movie = runtime
        .catalog
        .upsert_movie(marquee_core::UpsertMovieInput {
            title: format!("PG Lock Movie {tag}"),
            year: Some(2024),
            overview: None,
            status: Some("released".to_string()),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: Some(120),
            content_rating: None,
            original_language: Some("en".to_string()),
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            collection_id: None,
            external_ids: vec![(
                marquee_domain::ExternalIdProvider::TmdbMovie,
                format!("830{}", &tag[..6]),
            )],
            aliases: vec![],
            genres: vec![],
            synced_now: true,
        })
        .await
        .expect("upsert movie");

    let target = runtime
        .targets
        .create_target(marquee_core::CreateVersionTargetInput {
            media_item_id: movie.id,
            library_id: lib_a.id,
            root_folder_id: lib_a.root_folders[0].id,
            label: "Default".to_string(),
            folder_path: format!("PG Lock Movie {tag} (2024)"),
            quality_profile_id: None,
            monitored: true,
            monitor_preset: marquee_domain::MonitorPreset::All,
            monitor_new_items: marquee_domain::MonitorNewItems::All,
            edition: None,
            preferred_language: None,
            minimum_availability: marquee_domain::MinimumAvailability::Released,
            use_season_folders: true,
            source_kind: marquee_domain::SourceKind::Manual,
            tag_ids: vec![],
            inherit_library_defaults: false,
            inherit_library_default_tags: Some(false),
        })
        .await
        .expect("create target");

    // Race library_a update + target relocation to lib_b + lib_a delete concurrently.
    let rt1 = runtime.clone();
    let rt2 = runtime.clone();
    let rt3 = runtime.clone();
    let lib_a_id = lib_a.id;
    let lib_b_id = lib_b.id;
    let rf_b_id = lib_b.root_folders[0].id;
    let tid = target.summary.id;

    let t1 = tokio::spawn(async move {
        rt1.targets
            .move_target(
                marquee_core::MoveTargetRequest {
                    version_target_id: tid,
                    dest_library_id: lib_b_id,
                    dest_root_folder_id: rf_b_id,
                    dest_folder_path: None,
                    new_label: None,
                    new_edition: None,
                    new_tag_ids: None,
                    move_files: false,
                    collision_action: marquee_core::MoveCollisionAction::Fail,
                    routing_mode: None,
                    routed_by_rule_id: None,
                },
                tokio_util::sync::CancellationToken::new(),
            )
            .await
    });
    let t2 = tokio::spawn(async move {
        rt2.libraries
            .update(
                lib_a_id,
                marquee_core::UpdateLibraryInput {
                    name: Some(format!("PG Lock Lib A Updated {tag}")),
                    ..Default::default()
                },
            )
            .await
    });
    let t3 = tokio::spawn(async move { rt3.libraries.delete(lib_a_id).await });

    let (r1, r2, r3) = tokio::join!(t1, t2, t3);
    for (label, res_str) in [
        ("move_target", format!("{:?}", r1.unwrap())),
        ("update_library", format!("{:?}", r2.unwrap())),
        ("delete_library", format!("{:?}", r3.unwrap())),
    ] {
        assert!(
            !res_str.contains("deadlock") && !res_str.contains("40P01"),
            "{label} must never fail with PG deadlock: {res_str}"
        );
    }
}

#[tokio::test]
async fn pg_concurrent_live_activity_and_target_notification_lock_ordering() {
    use marquee_db::PgLockExt;
    use marquee_db::entities::{libraries, media_items, root_folders, sessions, user_push_devices, version_targets};
    use sea_orm::{ActiveModelTrait, EntityTrait, Set};

    let Ok(pg_url) = std::env::var("TEST_POSTGRES_URL") else {
        return;
    };
    let db = marquee_core::connect_migrate_and_bootstrap(&pg_url)
        .await
        .expect("connect, migrate, and bootstrap pg");
    let key = std::sync::Arc::new(marquee_core::SecretKey::ephemeral_for_tests());
    let runtime = AppRuntime::new(db, key);
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let admin = match runtime
        .auth
        .initial_setup(
            marquee_core::SetupRequest {
                username: format!("pg_la_admin_{tag}"),
                email: None,
                password: secrecy::SecretString::from("StrongPass123!".to_string()),
            },
            None,
            None,
        )
        .await
    {
        Ok((p, _)) => p,
        Err(marquee_core::CoreError::Conflict(_)) => {
            use marquee_db::entities::{roles, user_roles, users};
            use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
            let now_fx = chrono::Utc::now().fixed_offset();
            let uid = uuid::Uuid::new_v4();
            let uname = format!("pg_la_user_{tag}");
            runtime
                .db
                .write_tx_retry(|tx| {
                    let uid_s = uid.to_string();
                    let uname_c = uname.clone();
                    Box::pin(async move {
                        let role = roles::Entity::find()
                            .filter(roles::Column::Name.eq("Admin"))
                            .one(tx)
                            .await?
                            .expect("Admin role seeded");
                        users::ActiveModel {
                            id: Set(uid_s.clone()),
                            username: Set(uname_c),
                            password_hash: Set(Some("unused".to_string())),
                            disabled: Set(false),
                            preferences_json: Set("{}".to_string()),
                            created_at: Set(now_fx),
                            updated_at: Set(now_fx),
                            ..Default::default()
                        }
                        .insert(tx)
                        .await?;
                        user_roles::ActiveModel {
                            user_id: Set(uid_s),
                            role_id: Set(role.id),
                            source: Set("manual".to_string()),
                        }
                        .insert(tx)
                        .await?;
                        Ok::<_, sea_orm::DbErr>(())
                    })
                })
                .await
                .expect("seed isolated pg_la user");
            marquee_core::AuthPrincipal {
                user_id: marquee_domain::UserId::from(uid),
                username: uname,
                email: None,
                roles: vec!["Admin".to_string()],
                permissions: ["library.view".to_string()].into_iter().collect(),
                auth_method: marquee_core::AuthMethod::Session,
                api_key_id: None,
                session_token_hash: None,
                session_provider: Some("local".to_string()),
                session_subject: None,
                credential_expires_at: None,
                auth_epoch: 0,
            }
        }
        Err(e) => panic!("setup admin failed: {e}"),
    };

    let now = chrono::Utc::now().fixed_offset();
    let (target_id, dev_id) = runtime
        .db
        .write_tx_retry(|tx| {
            let uid = admin.user_id.to_string();
            let tag = tag.clone();
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set(format!("PG LA Lib {tag}")),
                    media_type: Set("movie".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let rf = root_folders::ActiveModel {
                    library_id: Set(lib.id),
                    path: Set(format!("/tmp/pg_la_{tag}")),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("movie".to_string()),
                    title: Set(format!("PG LA Film {tag}")),
                    sort_title: Set(format!("pg la film {tag}")),
                    status: Set("released".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let target = version_targets::ActiveModel {
                    media_item_id: Set(item.id),
                    library_id: Set(lib.id),
                    root_folder_id: Set(rf.id),
                    label: Set("1080p".to_string()),
                    folder_path: Set(format!("PG LA Film {tag}")),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(false),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let sess = sessions::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()),
                    user_id: Set(uid.clone()),
                    token_hash: Set(format!("pg-la-tok-{tag}")),
                    client_kind: Set("mobile_ios".to_string()),
                    expires_at: Set(now + chrono::Duration::days(1)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let dev = user_push_devices::ActiveModel {
                    user_id: Set(uid),
                    session_id: Set(sess.id),
                    platform: Set("ios".to_string()),
                    transport: Set("relay".to_string()),
                    push_provider: Set("apns".to_string()),
                    apns_environment: Set("production".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, marquee_core::CoreError>((target.id, dev.id))
            })
        })
        .await
        .expect("seed target & device");

    let rt1 = runtime.clone();
    let rt2 = runtime.clone();
    let uid = admin.user_id;
    let admin_p = admin.clone();
    let t1 = tokio::spawn(async move {
        for _ in 0..8 {
            rt1.mobile_push
                .register_live_activity(
                    &admin_p,
                    marquee_core::RegisterLiveActivityInput {
                        device_id: dev_id,
                        version_target_id: target_id,
                        episode_id: None,
                        push_token: secrecy::SecretString::from(
                            "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"
                                .to_string(),
                        ),
                        ttl_hours: Some(4),
                    },
                )
                .await?;
        }
        Ok::<_, marquee_core::CoreError>(())
    });
    let t2 = tokio::spawn(async move {
        for i in 0..8 {
            rt2.db
                .write_tx_retry(|tx| {
                    Box::pin(async move {
                        let _ = version_targets::Entity::find_by_id(target_id)
                            .lock_exclusive_pg(tx)
                            .one(tx)
                            .await?;
                        let _ = marquee_core::enqueue_mobile_notification_for_users_tx(
                            tx,
                            &[uid],
                            None,
                            &marquee_core::MobileNotificationInput {
                                category: "request_available".to_string(),
                                title: format!("Ready {i}"),
                                body: "Movie imported".to_string(),
                                deep_link: None,
                                metadata: marquee_core::MobileNotificationMetadata::default(),
                            },
                        )
                        .await?;
                        Ok::<_, marquee_core::CoreError>(())
                    })
                })
                .await?;
        }
        Ok::<_, marquee_core::CoreError>(())
    });

    let (r1, r2) = tokio::join!(t1, t2);
    r1.unwrap().expect("register_live_activity must not deadlock");
    r2.unwrap().expect("target notification insert must not deadlock");
}
