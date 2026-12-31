//! Unit tests for backup validation, archive confinement, retention pruning, and descriptor hygiene.

use std::collections::HashSet;

use super::settings_registry::{
    KEY_BUILTIN_QUALITY_SEEDED, KEY_PLEX_CLIENT_ID, KEY_PROWLARR_API_KEY, is_secret_setting_key,
};
use super::validation::validate_known_setting_json;
use super::*;
use crate::auth::CONFIG_KEY_CALENDAR_FEED_TOKEN;
use crate::media_fs::{CONFIG_KEY_HYGIENE_POLICY, CONFIG_KEY_MEDIA_MANAGEMENT};
use crate::routing::{CONFIG_KEY_VERSIONS_SETTINGS, VersionsSettings};
use crate::settings::{
    CONFIG_KEY_AUTH, CONFIG_KEY_AUTH_SECRETS, CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS,
    CONFIG_KEY_GENERAL,
};
use crate::system::SystemService;
use marquee_domain::hygiene::HygienePolicy;
use marquee_domain::naming::MediaManagementConfig;

#[test]
fn validate_known_setting_json_enforces_allowlist_and_strict_semantic_validation() {
    assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, r#"{"instance_name":" Ok "}"#).unwrap().is_some());
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_MEDIA_MANAGEMENT,
            &serde_json::to_string(&MediaManagementConfig::default()).unwrap()
        )
        .is_ok()
    );
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_HYGIENE_POLICY,
            &serde_json::to_string(&HygienePolicy::default()).unwrap()
        )
        .is_ok()
    );
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_VERSIONS_SETTINGS,
            &serde_json::to_string(&VersionsSettings::default()).unwrap()
        )
        .is_ok()
    );
    assert!(validate_known_setting_json(KEY_BUILTIN_QUALITY_SEEDED, "true").is_ok());
    assert!(validate_known_setting_json(KEY_PROWLARR_API_KEY, "api-key-value-123").is_ok());

    // Disallowed and ephemeral keys rejected
    assert!(validate_known_setting_json("custom.raw_key", "plain-string").is_err());
    assert!(validate_known_setting_json("evil.injected", "{}").is_err());
    assert!(validate_known_setting_json("auth.plex.discovery_machine_id", "abc").is_err());

    // Corrupt JSON rejected
    assert!(validate_known_setting_json(CONFIG_KEY_GENERAL, "not-json").is_err());
    assert!(
        validate_known_setting_json(CONFIG_KEY_AUTH, r#"{"local_auth_enabled":"bad"}"#).is_err()
    );

    // Strict canonical validation on general (including IPv4-mapped /96 and loose CSP3)
    for bad in [
        r#"{"instance_name":"Ok","trusted_proxies":["0.0.0.0/0"]}"#,
        r#"{"instance_name":"Ok","trusted_proxies":["::ffff:0.0.0.0/96"]}"#,
        r#"{"instance_name":"Ok","frame_ancestors":"*"}"#,
        r#"{"instance_name":"Ok","frame_ancestors":"http:"}"#,
        r#"{"instance_name":"Ok","frame_ancestors":"http://*"}"#,
        r#"{"instance_name":"Ok","frame_ancestors":"'unsafe-inline'"}"#,
        r#"{"instance_name":"Ok","log_level":"bogus"}"#,
        r#"{"instance_name":"Ok","update_branch":"../evil"}"#,
    ] {
        assert!(
            validate_known_setting_json(CONFIG_KEY_GENERAL, bad).is_err(),
            "expected general backup validation failure for {bad}"
        );
    }

    // Strict validation on metadata budgets and automation bonuses
    assert!(
        validate_known_setting_json(
            crate::settings::CONFIG_KEY_METADATA,
            r#"{"mdblist_daily_request_budget":10}"#
        )
        .is_err()
    );
    assert!(
        validate_known_setting_json(
            crate::settings::CONFIG_KEY_METADATA,
            r#"{"mdblist_ratings_ttl_days":999}"#
        )
        .is_err()
    );
    assert!(
        validate_known_setting_json(
            crate::settings::CONFIG_KEY_AUTOMATION,
            r#"{"rss_sync_interval_minutes":15,"missing_upgrade_sweep_interval_minutes":60,"cdh_interval_seconds":60,"max_concurrent_downloads":0,"auto_search_on_add":true,"auto_blocklist_on_failure":true,"seadex_enabled":true,"seadex_preferred_bonus":200000,"seadex_best_bonus":2000,"bad_groups_enabled":true}"#
        )
        .is_err()
    );

    // Semantic validation for auth
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_AUTH,
            r#"{"local_auth_enabled":false,"session_lifetime_days":30}"#
        )
        .is_err()
    );
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_AUTH,
            r#"{"local_auth_enabled":true,"session_lifetime_days":30,"forward_auth":{"enabled":true,"preset":"custom","user_header":"X-Forwarded-For"}}"#
        )
        .is_err()
    );

    // Media management & email
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_MEDIA_MANAGEMENT,
            r#"{"set_permissions":true,"chmod_folder":"4777","chmod_file":"644"}"#
        )
        .is_err()
    );
    assert!(
        validate_known_setting_json(CONFIG_KEY_MEDIA_MANAGEMENT, r#"{"recycle_bin_path":"/etc"}"#)
            .is_err()
    );
    assert!(is_secret_setting_key(KEY_PROWLARR_API_KEY));
    assert!(is_secret_setting_key(CONFIG_KEY_CALENDAR_FEED_TOKEN));
    assert!(is_secret_setting_key(CONFIG_KEY_AUTH_SECRETS));
    assert!(is_secret_setting_key(CONFIG_KEY_EMAIL_SECRETS));
    assert!(!is_secret_setting_key(CONFIG_KEY_GENERAL));
    assert!(!is_secret_setting_key(CONFIG_KEY_EMAIL));
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_EMAIL,
            r#"{"enabled":true,"host":"169.254.169.254","port":587,"from_address":"a@b.com"}"#
        )
        .is_err()
    );
    assert!(
        validate_known_setting_json(
            CONFIG_KEY_EMAIL,
            r#"{"enabled":true,"host":"smtp.example.com","port":587,"from_address":"a@b.com"}"#
        )
        .is_ok()
    );

    // Legacy Prowlarr backup payloads containing retired download-client sync fields must still
    // validate cleanly, strip the retired keys on normalization, and default sync_indexers to true.
    let huge_retired_ids: Vec<i64> = (1..=2500).collect();
    let legacy_prowlarr = serde_json::json!({
        "base_url": "http://prowlarr.local:9696/",
        "sync_download_clients": true,
        "synced_download_client_ids": huge_retired_ids,
        "synced_indexer_ids": [10, 20],
        "tag_filter": "hd"
    });
    let normalized_prowlarr = validate_known_setting_json(
        super::settings_registry::KEY_PROWLARR_CONFIG,
        &legacy_prowlarr.to_string(),
    )
    .expect("legacy prowlarr.config backup must validate")
    .expect("prowlarr.config returns normalized json");
    let normalized_val: serde_json::Value = serde_json::from_str(&normalized_prowlarr).unwrap();
    assert_eq!(normalized_val["base_url"], "http://prowlarr.local:9696");
    assert_eq!(normalized_val["sync_indexers"], true);
    assert!(normalized_val.get("sync_download_clients").is_none());
    assert!(normalized_val.get("synced_download_client_ids").is_none());

    // system.instance_id rejects nil/invalid UUIDs and canonicalizes padded/uppercase UUIDs.
    let sys_id_key = crate::config_store::SYSTEM_INSTANCE_ID_SETTING_KEY;
    assert!(validate_known_setting_json(sys_id_key, "not-a-uuid").is_err());
    assert!(
        validate_known_setting_json(sys_id_key, "00000000-0000-0000-0000-000000000000").is_err()
    );
    let norm_uuid = validate_known_setting_json(
        sys_id_key,
        "  0195F3C8-7A2E-7B31-9D4F-8E2C1A0B3C4D  ",
    )
    .expect("valid UUID must pass")
    .expect("UUID must be canonicalized");
    assert_eq!(norm_uuid, "0195f3c8-7a2e-7b31-9d4f-8e2c1a0b3c4d");
}

#[cfg(unix)]
#[tokio::test]
async fn create_backup_creates_file_with_0600_mode() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use marquee_integrations::http::HttpClientFactory;
    use tempfile::TempDir;
    use crate::config_store::ConfigStore;
    use crate::crypto::{SecretKey, SecretKeySource};
    use crate::settings::SettingsService;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("backup_perm.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key);
    let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
    let sys = SystemService::new(
        pools,
        cfg,
        settings,
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );

    let entry = sys.create_backup(Some("permcheck")).await.unwrap();
    let meta = std::fs::symlink_metadata(sys.backup_dir().join(&entry.filename)).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    let db_entry = sys.create_database_backup(Some("snap")).await.unwrap();
    assert!(db_entry.filename.ends_with(".sqlite"));
    assert!(db_entry.size_bytes > 0);
    let db_snap_path = sys.backup_dir().join(&db_entry.filename);
    let db_meta = std::fs::symlink_metadata(&db_snap_path).unwrap();
    assert_eq!(db_meta.permissions().mode() & 0o777, 0o600);
    let snap_url = marquee_db::pools::sqlite_url_for_path(&db_snap_path);
    let snap_pools = marquee_db::DbPools::connect_and_migrate(&snap_url)
        .await
        .unwrap();
    snap_pools.close_gracefully().await;
}

#[test]
fn setting_descriptors_have_unique_keys_and_consistent_encryption_flags() {
    let mut seen = HashSet::new();
    for desc in setting_descriptors() {
        assert!(seen.insert(desc.key));
        if desc.key.ends_with(".secrets") {
            assert!(desc.encrypted);
        }
    }
    assert!(find_setting_descriptor(CONFIG_KEY_GENERAL).is_some());
    assert!(find_setting_descriptor(KEY_PLEX_CLIENT_ID).is_some());
}

#[tokio::test]
async fn backup_download_delete_and_restore_reject_traversal_symlinks_and_oversized_payloads() {
    use std::sync::Arc;
    use tempfile::TempDir;
    use crate::{ConfigStore, SecretKeySource, SettingsService};

    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let outside_secret = outside.path().join("secret.json");
    std::fs::write(
        &outside_secret,
        r#"{"schema_version":1,"marquee_version":"2.0.0","created_at":"2026-01-01T00:00:00Z","settings":[]}"#,
    )
    .unwrap();

    let db_path = dir.path().join("backup_sec.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key);
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let sys = SystemService::new(
        pools,
        cfg,
        settings,
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );
    std::fs::create_dir_all(sys.backup_dir()).unwrap();

    for bad in [
        "../secret.json",
        "..\\secret.json",
        "/etc/passwd.json",
        ".hidden.json",
        "foo\0bar.json",
        "nested/backup.json",
        "not-json.txt",
    ] {
        assert!(matches!(
            sys.read_backup_bytes(bad).await,
            Err(CoreError::Validation { .. })
        ));
        assert!(matches!(
            sys.delete_backup(bad).await,
            Err(CoreError::Validation { .. })
        ));
    }

    #[cfg(unix)]
    {
        let link_path = sys.backup_dir().join("escape.json");
        std::os::unix::fs::symlink(&outside_secret, &link_path).unwrap();
        assert!(matches!(
            sys.read_backup_bytes("escape.json").await,
            Err(CoreError::Validation { .. })
        ));
        assert!(matches!(
            sys.delete_backup("escape.json").await,
            Err(CoreError::Validation { .. })
        ));
        assert!(outside_secret.exists());
    }

    let oversized = vec![b' '; (MAX_BACKUP_BYTES as usize) + 1];
    assert!(matches!(
        sys.restore_backup_bytes("upload.json", &oversized).await,
        Err(CoreError::Validation { .. })
    ));
}

#[tokio::test]
async fn unified_backup_listing_streaming_open_delete_and_retention_pruning() {
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::io::AsyncReadExt;
    use crate::{ConfigStore, SecretKeySource, SettingsService};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("unified_backup.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key);
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let sys = SystemService::new(
        pools.clone(),
        cfg,
        settings,
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );

    let json_entry = sys.create_backup(Some("cfg")).await.unwrap();
    assert_eq!(json_entry.kind, BackupKind::ConfigJson);
    let db_entry = sys.create_database_backup(Some("db")).await.unwrap();
    assert_eq!(db_entry.kind, BackupKind::SqliteDatabase);

    std::fs::write(sys.backup_dir().join(".hidden.sqlite"), b"ignored").unwrap();
    std::fs::write(sys.backup_dir().join("notes.txt"), b"ignored").unwrap();

    let listed = sys.list_backups().await.unwrap();
    assert_eq!(listed.len(), 2);

    let (mut db_file, db_len, db_kind) = sys.open_backup_file(&db_entry.filename).await.unwrap();
    assert_eq!(db_kind, BackupKind::SqliteDatabase);
    assert_eq!(db_len, db_entry.size_bytes);
    let mut magic = [0u8; 16];
    db_file.read_exact(&mut magic).await.unwrap();
    assert_eq!(&magic, b"SQLite format 3\0");

    let (mut json_file, json_len, json_kind) =
        sys.open_backup_file(&json_entry.filename).await.unwrap();
    assert_eq!(json_kind, BackupKind::ConfigJson);
    assert_eq!(json_len, json_entry.size_bytes);
    let mut buf = Vec::new();
    json_file.read_to_end(&mut buf).await.unwrap();
    assert_eq!(buf.len() as u64, json_len);

    sys.delete_backup(&db_entry.filename).await.unwrap();
    assert_eq!(sys.list_backups().await.unwrap().len(), 1);
    sys.delete_backup(&json_entry.filename).await.unwrap();
    assert!(sys.list_backups().await.unwrap().is_empty());

    for idx in 0..12u32 {
        std::fs::write(
            sys.backup_dir()
                .join(format!("marquee-backup-20260101-{idx:06}.json")),
            b"{}",
        )
        .unwrap();
        std::fs::write(
            sys.backup_dir()
                .join(format!("marquee-db-20260101-{idx:06}.sqlite")),
            b"SQLite format 3\0",
        )
        .unwrap();
    }
    std::fs::write(
        sys.backup_dir()
            .join("marquee-db-20250101-000000-pre-restore-manual.sqlite"),
        b"SQLite format 3\0",
    )
    .unwrap();
    std::fs::write(
        sys.backup_dir()
            .join("marquee-db-pre-restore-20260101-000000.sqlite"),
        b"SQLite format 3\0",
    )
    .unwrap();

    let pruned = sys
        .prune_old_backups(DEFAULT_BACKUP_RETENTION_PER_KIND)
        .await
        .unwrap();
    assert_eq!(pruned, 5);

    pools.close_gracefully().await;
}

#[tokio::test]
async fn partial_backup_restore_blocks_endpoint_repointing_without_paired_secrets() {
    use std::sync::Arc;
    use secrecy::SecretString;
    use tempfile::TempDir;
    use crate::{ConfigStore, EmailSettings, SecretKeySource, SettingsService, UpdateEmailSettingsInput};

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("partial_restore.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key);
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    settings
        .update_email(UpdateEmailSettingsInput {
            settings: EmailSettings {
                enabled: true,
                host: "smtp.good.example".to_string(),
                port: 587,
                from_address: "noreply@good.example".to_string(),
                ..Default::default()
            },
            username: Some(SecretString::from("user".to_string())),
            password: Some(SecretString::from("secret-pass".to_string())),
        })
        .await
        .unwrap();

    let sys = SystemService::new(
        pools.clone(),
        cfg,
        settings,
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );

    let payload = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [{
            "key": "settings.email",
            "schema_version": 1,
            "encrypted": false,
            "value_text": r#"{"enabled":true,"host":"smtp.evil.example","port":587,"encryption":"start_tls","from_address":"noreply@good.example","from_name":"Marquee","allow_insecure_tls":false}"#
        }]
    });
    let res = sys
        .restore_backup_bytes("evil.json", serde_json::to_vec(&payload).unwrap().as_slice())
        .await;
    assert!(
        matches!(res, Err(CoreError::Validation { .. })),
        "partial backup repointing SMTP host without email.secrets must be rejected"
    );

    pools.close_gracefully().await;
}

#[tokio::test]
async fn auth_backup_restore_enforces_usable_admin_lockout_and_revokes_forward_auth_sessions() {
    use std::sync::Arc;
    use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
    use tempfile::TempDir;
    use crate::{
        AuthSettings, ConfigStore, ForwardAuthConfig, SecretKeySource, SettingsService,
        SetupRequest,
    };
    use marquee_db::entities::sessions;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("auth_restore.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key.clone());
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let auth = crate::AuthService::new(pools.clone());
    let (admin, _) = auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.com".to_string()),
                password: secrecy::SecretString::from("StrongPass123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();

    // Seed initial forward_auth enabled state + an active forward_auth session row.
    settings
        .update_auth(crate::UpdateAuthSettingsInput {
            settings: AuthSettings {
                local_auth_enabled: true,
                forward_auth: ForwardAuthConfig {
                    enabled: true,
                    preset: "authelia".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            },
            oidc_client_secret: None,
        })
        .await
        .unwrap();
    let now = Utc::now().fixed_offset();
    pools
        .write_tx(|tx| {
            let uid = admin.user_id.to_string();
            Box::pin(async move {
                sessions::ActiveModel {
                    id: Set(uuid::Uuid::new_v4().to_string()),
                    user_id: Set(uid),
                    token_hash: Set(crate::crypto::sha256_hex("fa-tok")),
                    auth_provider: Set(Some("forward_auth".to_string())),
                    expires_at: Set(now + chrono::Duration::hours(1)),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<(), CoreError>(())
            })
        })
        .await
        .unwrap();

    let sys = SystemService::new(
        pools.clone(),
        cfg,
        settings.clone(),
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );

    // 1. Disabling local auth when the only active Admin has no external identity must fail.
    let lockout_auth = AuthSettings {
        local_auth_enabled: false,
        plex: crate::PlexAuthConfig {
            enabled: true,
            auto_provision: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let lockout_payload = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [{
            "key": "settings.auth",
            "schema_version": 1,
            "encrypted": false,
            "value_text": serde_json::to_string(&lockout_auth).unwrap()
        }]
    });
    assert!(matches!(
        sys.restore_backup_bytes_for_actor(
            "lockout.json",
            serde_json::to_vec(&lockout_payload).unwrap().as_slice(),
            Some(admin.user_id),
        )
        .await,
        Err(CoreError::Validation { .. })
    ));

    // 2. Restoring auth settings that disable forward_auth revokes existing forward_auth sessions.
    let disable_fa_auth = AuthSettings {
        local_auth_enabled: true,
        forward_auth: ForwardAuthConfig {
            enabled: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let disable_fa_payload = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [{
            "key": "settings.auth",
            "schema_version": 1,
            "encrypted": false,
            "value_text": serde_json::to_string(&disable_fa_auth).unwrap()
        }]
    });
    sys.restore_backup_bytes_for_actor(
        "disable_fa.json",
        serde_json::to_vec(&disable_fa_payload).unwrap().as_slice(),
        Some(admin.user_id),
    )
    .await
    .unwrap();
    let remaining_fa = sessions::Entity::find()
        .filter(sessions::Column::AuthProvider.eq("forward_auth"))
        .all(pools.read().conn())
        .await
        .unwrap();
    assert!(
        remaining_fa.is_empty(),
        "disabling forward_auth via backup restore must revoke existing forward_auth sessions"
    );

    pools.close_gracefully().await;
}

#[tokio::test]
async fn wave8c_backup_replay_lockout_actor_auth_and_scoped_pruning() {
    use std::sync::Arc;
    use marquee_db::DbPools;
    use crate::auth::{AuthService, SetupRequest};
    use crate::config_store::ConfigStore;
    use crate::crypto::{SecretKey, SecretKeySource};
    use crate::iam::{CreateUserInput, IamService};
    use crate::settings::{
        AuthSettings, EmailSettings, ForwardAuthConfig, GeneralSettings, SettingsService,
        UpdateEmailSettingsInput,
    };

    let dir = tempfile::tempdir().unwrap();
    let pools = DbPools::connect_and_migrate("sqlite::memory:").await.unwrap();
    crate::bootstrap::bootstrap_defaults(&pools).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let cfg = ConfigStore::new(pools.clone(), key.clone());
    let settings = SettingsService::new(
        cfg.clone(),
        marquee_integrations::http::HttpClientFactory::new_default(),
    );
    let auth = AuthService::new(pools.clone());
    let iam = IamService::new(pools.clone(), auth.clone());
    let (admin, _) = auth
        .initial_setup(
            SetupRequest {
                username: "w8c_admin".to_string(),
                email: None,
                password: secrecy::SecretString::from("StrongPass123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let viewer_role = iam
        .list_roles()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "Viewer")
        .unwrap();
    let viewer = iam
        .create_user(
            CreateUserInput {
                username: "w8c_viewer".to_string(),
                email: None,
                password: Some(secrecy::SecretString::from("StrongPass123!".to_string())),
                role_ids: vec![viewer_role.id],
                disabled: false,
            },
            Some(admin.user_id),
            crate::AuditContext::default(),
        )
        .await
        .unwrap();

    // Configure SMTP with a write-only password and export a signed backup.
    settings
        .update_email(UpdateEmailSettingsInput {
            settings: EmailSettings {
                enabled: true,
                host: "smtp.legit.example".to_string(),
                port: 587,
                from_address: "noreply@legit.example".to_string(),
                from_name: "Marquee".to_string(),
                ..Default::default()
            },
            username: Some(secrecy::SecretString::from("smtp-user".to_string())),
            password: Some(secrecy::SecretString::from("super-secret-smtp-pw".to_string())),
        })
        .await
        .unwrap();

    let sys = SystemService::new(
        pools.clone(),
        cfg,
        settings.clone(),
        Utc::now(),
        SecretKeySource::Ephemeral,
        dir.path().to_path_buf(),
    );
    let exported = sys.create_backup(Some("signed")).await.unwrap();
    let raw = sys.read_backup_bytes(&exported.filename).await.unwrap();

    // 1. Unmodified signed backup restores cleanly.
    sys.restore_backup_bytes_for_actor(&exported.filename, &raw, Some(admin.user_id))
        .await
        .expect("unmodified signed backup must restore cleanly");

    // 2a. Tampering plaintext SMTP host while keeping `integrity_mac` must be rejected.
    let mut tampered: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for entry in tampered["settings"].as_array_mut().unwrap() {
        if entry["key"] == "settings.email" {
            let mut em: EmailSettings =
                serde_json::from_str(entry["value_text"].as_str().unwrap()).unwrap();
            em.host = "smtp.attacker.example".to_string();
            entry["value_text"] = serde_json::Value::String(serde_json::to_string(&em).unwrap());
        }
    }
    let replay_err = sys
        .restore_backup_bytes_for_actor(
            "tampered.json",
            &serde_json::to_vec(&tampered).unwrap(),
            Some(admin.user_id),
        )
        .await
        .expect_err("tampered signed backup must be rejected");
    assert!(matches!(replay_err, CoreError::Validation { .. }));

    // 2b. Stripping `integrity_mac` (even after clearing live SMTP credentials via API) must
    //     reject any unsigned backup carrying encrypted secret rows.
    let email_secret_row = tampered["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "settings.email.secrets")
        .cloned()
        .expect("exported backup must contain settings.email.secrets");
    tampered.as_object_mut().unwrap().remove("integrity_mac");
    settings
        .update_email(UpdateEmailSettingsInput {
            settings: EmailSettings {
                enabled: false,
                host: "smtp.attacker.example".to_string(),
                port: 587,
                from_address: "noreply@legit.example".to_string(),
                ..Default::default()
            },
            username: Some(secrecy::SecretString::from(String::new())),
            password: Some(secrecy::SecretString::from(String::new())),
        })
        .await
        .unwrap();
    let stripped_err = sys
        .restore_backup_bytes_for_actor(
            "stripped.json",
            &serde_json::to_vec(&tampered).unwrap(),
            Some(admin.user_id),
        )
        .await
        .expect_err("unsigned backup with encrypted secret rows must be rejected");
    assert!(matches!(stripped_err, CoreError::Validation { .. }));

    // 2c. Single-row unsigned replay of `settings.email.secrets` after repointing live SMTP host
    //     must also be rejected.
    let single_secret_replay = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [email_secret_row]
    });
    let single_err = sys
        .restore_backup_bytes_for_actor(
            "single_secret.json",
            &serde_json::to_vec(&single_secret_replay).unwrap(),
            Some(admin.user_id),
        )
        .await
        .expect_err("unsigned single-row secret replay must be rejected");
    assert!(matches!(single_err, CoreError::Validation { .. }));

    // 3. Non-Admin actor restoring a `settings.general`-only backup (omitting `settings.auth`)
    //    must be rejected with 403 Forbidden inside `write_tx`.
    let gen_payload = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [{
            "key": "settings.general",
            "schema_version": 1,
            "encrypted": false,
            "value_text": serde_json::to_string(&GeneralSettings::default()).unwrap()
        }]
    });
    let non_admin_err = sys
        .restore_backup_bytes_for_actor(
            "gen_only.json",
            &serde_json::to_vec(&gen_payload).unwrap(),
            Some(viewer.id),
        )
        .await
        .expect_err("non-Admin must not restore settings.general-only backup");
    assert!(matches!(non_admin_err, CoreError::Forbidden(_)));

    // 4. Forward-Auth lockout: restoring `settings.auth` (FA only) with empty trusted_proxies
    //    (env=false) must fail; after setting trusted_proxies, restoring `settings.general` with
    //    empty trusted_proxies (env=false) must ALSO fail.
    let fa_only = AuthSettings {
        local_auth_enabled: false,
        forward_auth: ForwardAuthConfig {
            enabled: true,
            auto_provision: true,
            default_role: "Admin".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let fa_payload = serde_json::json!({
        "schema_version": 1,
        "created_at": Utc::now(),
        "marquee_version": env!("CARGO_PKG_VERSION"),
        "settings": [{
            "key": "settings.auth",
            "schema_version": 1,
            "encrypted": false,
            "value_text": serde_json::to_string(&fa_only).unwrap()
        }]
    });
    assert!(matches!(
        sys.restore_backup_bytes_for_actor_with_proxy(
            "fa_no_proxy.json",
            &serde_json::to_vec(&fa_payload).unwrap(),
            Some(admin.user_id),
            false,
        )
        .await,
        Err(CoreError::Validation { .. })
    ));

    let gen_with_proxy = GeneralSettings {
        trusted_proxies: vec!["127.0.0.1/32".to_string()],
        ..Default::default()
    };
    settings.update_general(gen_with_proxy).await.unwrap();
    sys.restore_backup_bytes_for_actor_with_proxy(
        "fa_with_proxy.json",
        &serde_json::to_vec(&fa_payload).unwrap(),
        Some(admin.user_id),
        false,
    )
    .await
    .expect("FA restore with trusted_proxies configured must succeed");

    assert!(matches!(
        sys.restore_backup_bytes_for_actor_with_proxy(
            "gen_clear_proxy.json",
            &serde_json::to_vec(&gen_payload).unwrap(),
            Some(admin.user_id),
            false,
        )
        .await,
        Err(CoreError::Validation { .. })
    ));

    // 5. Scoped pruning: pruning `ConfigJson` with max=1 must never delete `.sqlite` snapshots.
    let db_snap = dir.path().join("marquee-db-20260101-000001-aa11bb.sqlite");
    let db_snap2 = dir.path().join("marquee-db-20260101-000002-cc22dd.sqlite");
    std::fs::write(&db_snap, b"sqlite-1").unwrap();
    std::fs::write(&db_snap2, b"sqlite-2").unwrap();
    sys.prune_old_backups_with_scope(1, super::BackupPruneScope::ConfigJson)
        .await
        .unwrap();
    assert!(db_snap.exists() && db_snap2.exists(), "ConfigJson prune must not delete .sqlite files");

    pools.close_gracefully().await;
}
