//! Unit and service tests for mobile push devices, preferences, inbox, and settings backup parity.
//!
//! Covers device CRUD, 10-device cap, foreign-user isolation, UnifiedPush SSRF vs allowlist,
//! APNs/FCM token checks, test-push cooldown/outbox enqueue, preferences validation, inbox
//! pagination + 4-case `mark_read`, and `get_mobile_home` unread notification count.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::SecretString;
use tempfile::TempDir;

use marquee_db::entities::{outbox_events, user_notifications};
use marquee_domain::UserId;

use crate::auth::{AuditContext, AuthPrincipal, SetupRequest};
use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::iam::CreateUserInput;
use crate::outbox::OUTBOX_TOPIC_MOBILE_PUSH;
use crate::runtime::AppRuntime;
use crate::settings::MobileSettings;

use super::{
    MAX_PUSH_DEVICES_PER_USER, MarkInboxReadInput, MobileInboxQuery, RegisterPushDeviceInput,
    UpdatePushDeviceInput, UpdatePushPreferencesInput,
};

const TEST_UA_PUB_B64: &str =
    "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
const TEST_AUTH_SECRET_B64: &str = "BTBZMqHH6r4Tts7J_aSIgg";

async fn boot_runtime_with_two_users() -> (TempDir, Arc<AppRuntime>, AuthPrincipal, AuthPrincipal) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("mobile_push.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let rt = Arc::new(AppRuntime::with_options_and_relays(
        pools,
        key,
        crate::crypto::SecretKeySource::EnvVar,
        marquee_integrations::http::HttpClientFactory::new_default(),
        dir.path().to_path_buf(),
        Some("https://relay.example.test".to_string()),
        None,
        Some("https://relay.example.test".to_string()),
        None,
        true,
    ));

    let (_admin, admin_tok) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: Some("admin@example.test".to_string()),
                password: SecretString::from("CorrectHorseBatteryStaple123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let admin = rt.auth.authenticate_session(&admin_tok).await.unwrap();

    let other_view = rt
        .iam
        .create_user(
            CreateUserInput {
                username: "bob".to_string(),
                email: Some("bob@example.test".to_string()),
                password: Some(SecretString::from("AnotherStrongPassword123!".to_string())),
                role_ids: vec![],
                disabled: false,
            },
            Some(admin.user_id),
            AuditContext::default(),
        )
        .await
        .unwrap();
    let (_, bob_tok) = rt
        .auth
        .issue_session_for_user(other_view.id, "local", None, None, None)
        .await
        .unwrap();
    let bob = rt.auth.authenticate_session(&bob_tok).await.unwrap();
    (dir, rt, admin, bob)
}

fn ios_apns_input(token_char: char) -> RegisterPushDeviceInput {
    RegisterPushDeviceInput {
        platform: "ios".to_string(),
        transport: "relay".to_string(),
        push_provider: Some("apns".to_string()),
        apns_environment: Some("production".to_string()),
        endpoint_or_token: Some(SecretString::from(token_char.to_string().repeat(64))),
        e2e_p256dh_b64: Some(TEST_UA_PUB_B64.to_string()),
        e2e_auth_secret: Some(SecretString::from(TEST_AUTH_SECRET_B64.to_string())),
        app_version: Some("1.0.0".to_string()),
    }
}

#[tokio::test]
async fn push_devices_crud_validation_ssrf_and_isolation() {
    let (_dir, rt, admin, bob) = Box::pin(boot_runtime_with_two_users()).await;

    // 1. Register iOS APNs device & verify secrets are not returned.
    let dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('a')))
        .await
        .unwrap();
    assert_eq!(dev.platform, "ios");
    assert_eq!(dev.transport, "relay");
    assert_eq!(dev.push_provider, "apns");
    assert!(dev.has_endpoint_or_token);
    assert!(dev.has_e2e_key);
    assert!(dev.is_current_session);

    // 2. Reject invalid APNs / FCM tokens and non-allowlisted LAN UnifiedPush URL.
    let mut bad_apns = ios_apns_input('z');
    bad_apns.endpoint_or_token = Some(SecretString::from("not-hex-token".to_string()));
    assert!(Box::pin(rt.mobile_push.register_device(&admin, bad_apns)).await.is_err());

    let bad_fcm = RegisterPushDeviceInput {
        platform: "android".to_string(),
        transport: "relay".to_string(),
        push_provider: Some("fcm".to_string()),
        apns_environment: None,
        endpoint_or_token: Some(SecretString::from("short".to_string())),
        e2e_p256dh_b64: Some(TEST_UA_PUB_B64.to_string()),
        e2e_auth_secret: Some(SecretString::from(TEST_AUTH_SECRET_B64.to_string())),
        app_version: None,
    };
    assert!(Box::pin(rt.mobile_push.register_device(&admin, bad_fcm)).await.is_err());

    let ssrf_up = RegisterPushDeviceInput {
        platform: "android".to_string(),
        transport: "unified_push".to_string(),
        push_provider: Some("unified_push".to_string()),
        apns_environment: None,
        endpoint_or_token: Some(SecretString::from("http://127.0.0.1:8080/topic".to_string())),
        e2e_p256dh_b64: Some(TEST_UA_PUB_B64.to_string()),
        e2e_auth_secret: Some(SecretString::from(TEST_AUTH_SECRET_B64.to_string())),
        app_version: None,
    };
    assert!(Box::pin(rt.mobile_push.register_device(&admin, ssrf_up.clone())).await.is_err());

    // Admin allowlist permits LAN UnifiedPush origin.
    rt.settings
        .update_mobile(MobileSettings {
            push_relay_enabled: true,
            unified_push_allowed_origins: vec!["http://127.0.0.1:8080".to_string()],
            include_mobile_deep_links: false,
        })
        .await
        .unwrap();
    let up_dev = Box::pin(rt.mobile_push.register_device(&admin, ssrf_up))
        .await
        .unwrap();
    assert_eq!(up_dev.transport, "unified_push");

    // 3. Foreign-user isolation (Bob cannot update, test, or delete Admin's device).
    assert!(matches!(
        Box::pin(rt.mobile_push.update_device(&bob, dev.id, UpdatePushDeviceInput::default()))
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.mobile_push.send_test_push(&bob, dev.id).await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.mobile_push.delete_device(&bob, dev.id).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn push_devices_test_push_cooldown_and_ten_device_cap() {
    let (_dir, rt, admin, _bob) = Box::pin(boot_runtime_with_two_users()).await;
    let dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('a')))
        .await
        .unwrap();

    // Test push enqueues zero-secret outbox row and enforces 15s cooldown.
    let tp = rt.mobile_push.send_test_push(&admin, dev.id).await.unwrap();
    assert!(tp.queued);
    assert!(matches!(
        rt.mobile_push.send_test_push(&admin, dev.id).await,
        Err(CoreError::TooManyRequests(_))
    ));
    let outbox_rows = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MOBILE_PUSH))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(outbox_rows.len(), 1);
    assert!(!outbox_rows[0].payload_json.contains(&"a".repeat(64)));

    // Reject test push on direct_poll and when relay is disabled.
    let poll_dev = Box::pin(rt.mobile_push.register_device(
        &admin,
        RegisterPushDeviceInput {
            platform: "ios".to_string(),
            transport: "direct_poll".to_string(),
            push_provider: None,
            apns_environment: None,
            endpoint_or_token: None,
            e2e_p256dh_b64: None,
            e2e_auth_secret: None,
            app_version: None,
        },
    ))
    .await
    .unwrap();
    assert!(rt.mobile_push.send_test_push(&admin, poll_dev.id).await.is_err());

    rt.settings
        .update_mobile(MobileSettings {
            push_relay_enabled: false,
            unified_push_allowed_origins: vec![],
            include_mobile_deep_links: false,
        })
        .await
        .unwrap();
    let dev2 = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('b')))
        .await
        .unwrap();
    assert!(rt.mobile_push.send_test_push(&admin, dev2.id).await.is_err());

    // Enforce 10-device cap per user.
    while rt.mobile_push.list_devices(&admin).await.unwrap().len() < MAX_PUSH_DEVICES_PER_USER as usize {
        Box::pin(rt.mobile_push.register_device(
            &admin,
            RegisterPushDeviceInput {
                platform: "android".to_string(),
                transport: "direct_poll".to_string(),
                push_provider: None,
                apns_environment: None,
                endpoint_or_token: None,
                e2e_p256dh_b64: None,
                e2e_auth_secret: None,
                app_version: None,
            },
        ))
        .await
        .unwrap();
    }
    assert!(
        Box::pin(rt.mobile_push.register_device(
            &admin,
            RegisterPushDeviceInput {
                platform: "android".to_string(),
                transport: "direct_poll".to_string(),
                push_provider: None,
                apns_environment: None,
                endpoint_or_token: None,
                e2e_p256dh_b64: None,
                e2e_auth_secret: None,
                app_version: None,
            },
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn push_preferences_validation_and_upsert_roundtrip() {
    let (_dir, rt, admin, _bob) = boot_runtime_with_two_users().await;

    let defaults = rt.mobile_push.get_preferences(admin.user_id).await.unwrap();
    assert!(defaults.enabled);
    assert!(defaults.categories.values().all(|&v| v));

    // Reject unknown category, mismatched quiet hours, and invalid timezone.
    let mut bad_cat = BTreeMap::new();
    bad_cat.insert("nonexistent_event".to_string(), false);
    assert!(
        rt.mobile_push
            .update_preferences(
                &admin,
                UpdatePushPreferencesInput {
                    enabled: true,
                    categories: bad_cat,
                    quiet_hours_start_min: None,
                    quiet_hours_end_min: None,
                    quiet_hours_tz: None,
                },
            )
            .await
            .is_err()
    );
    assert!(
        rt.mobile_push
            .update_preferences(
                &admin,
                UpdatePushPreferencesInput {
                    enabled: true,
                    categories: BTreeMap::new(),
                    quiet_hours_start_min: Some(1320),
                    quiet_hours_end_min: None,
                    quiet_hours_tz: Some("UTC".to_string()),
                },
            )
            .await
            .is_err()
    );
    assert!(
        rt.mobile_push
            .update_preferences(
                &admin,
                UpdatePushPreferencesInput {
                    enabled: true,
                    categories: BTreeMap::new(),
                    quiet_hours_start_min: Some(1320),
                    quiet_hours_end_min: Some(420),
                    quiet_hours_tz: Some("Mars/Olympus_Mons".to_string()),
                },
            )
            .await
            .is_err()
    );

    let mut cats = BTreeMap::new();
    cats.insert("download_failed".to_string(), false);
    let saved = rt
        .mobile_push
        .update_preferences(
            &admin,
            UpdatePushPreferencesInput {
                enabled: true,
                categories: cats,
                quiet_hours_start_min: Some(1320),
                quiet_hours_end_min: Some(420),
                quiet_hours_tz: Some("America/New_York".to_string()),
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.categories.get("download_failed"), Some(&false));
    assert_eq!(saved.categories.get("request_pending"), Some(&true));
    assert_eq!(saved.quiet_hours_tz.as_deref(), Some("America/New_York"));
}

#[tokio::test]
async fn inbox_listing_mark_read_four_case_validation_and_mobile_home_unread_count() {
    let (_dir, rt, admin, bob) = boot_runtime_with_two_users().await;
    let now = Utc::now();

    let insert_notif = |uid: UserId, title: &str, offset_secs: i64| {
        let db = rt.db.clone();
        let title = title.to_string();
        async move {
            let ts = (now + Duration::seconds(offset_secs)).fixed_offset();
            db.write_tx_retry(|tx| {
                let uid_s = uid.to_string();
                let title = title.clone();
                Box::pin(async move {
                    let row = user_notifications::ActiveModel {
                        user_id: Set(uid_s),
                        category: Set("request_pending".to_string()),
                        title: Set(title),
                        body: Set("Test body".to_string()),
                        deep_link: Set(Some("marquee://request/1".to_string())),
                        created_at: Set(ts),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<i64, CoreError>(row.id)
                })
            })
            .await
            .unwrap()
        }
    };

    let n1 = insert_notif(admin.user_id, "First", -30).await;
    let n2 = insert_notif(admin.user_id, "Second", -10).await;
    let n3 = insert_notif(admin.user_id, "Third", 0).await;
    let bob_n = insert_notif(bob.user_id, "Bob Only", 0).await;

    // Home projection reports accurate unread count for Admin.
    let home = rt.read_models.get_mobile_home(&admin, None).await.unwrap();
    assert_eq!(home.unread_notifications_count, 3);

    // Pagination + filters
    let page1 = rt
        .mobile_push
        .list_inbox(
            admin.user_id,
            MobileInboxQuery {
                limit: 2,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page1.items.len(), 2);
    assert!(page1.has_more);
    assert_eq!(page1.unread_count, 3);
    assert_eq!(page1.items[0].id, n3);

    let since_page = rt
        .mobile_push
        .list_inbox(
            admin.user_id,
            MobileInboxQuery {
                since: Some(now - Duration::seconds(20)),
                limit: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(since_page.items.len(), 2);

    // 4-case ID array validation on mark_read
    assert!(
        rt.mobile_push
            .mark_read(&admin, MarkInboxReadInput { all: false, ids: vec![] })
            .await
            .is_err()
    );
    assert!(
        rt.mobile_push
            .mark_read(&admin, MarkInboxReadInput { all: true, ids: vec![n1] })
            .await
            .is_err()
    );
    assert!(matches!(
        rt.mobile_push
            .mark_read(&admin, MarkInboxReadInput { all: false, ids: vec![999_999_999] })
            .await,
        Err(CoreError::NotFound(_))
    ));
    assert!(matches!(
        rt.mobile_push
            .mark_read(&admin, MarkInboxReadInput { all: false, ids: vec![bob_n] })
            .await,
        Err(CoreError::NotFound(_))
    ));
    // Duplicate valid IDs deduplicate cleanly and update once.
    let changed = rt
        .mobile_push
        .mark_read(&admin, MarkInboxReadInput { all: false, ids: vec![n1, n1] })
        .await
        .unwrap();
    assert_eq!(changed, 1);

    let remaining = rt
        .mobile_push
        .mark_read(&admin, MarkInboxReadInput { all: true, ids: vec![] })
        .await
        .unwrap();
    assert_eq!(remaining, 2);
    assert_eq!(rt.mobile_push.unread_count(admin.user_id).await.unwrap(), 0);
    assert_eq!(rt.mobile_push.unread_count(bob.user_id).await.unwrap(), 1);
    assert!(n2 > 0);
}
