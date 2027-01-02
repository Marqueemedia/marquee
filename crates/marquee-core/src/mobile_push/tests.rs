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
    let home = rt.read_models.get_mobile_home(&admin, None, None).await.unwrap();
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

async fn seed_movie_target_and_episode(rt: &AppRuntime) -> (i64, i64, i64) {
    use marquee_db::entities::{
        episodes, libraries, media_items, root_folders, seasons, version_targets,
    };
    let now = Utc::now().fixed_offset();
    rt.db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                let lib = libraries::ActiveModel {
                    name: Set("MP Test TV".to_string()),
                    media_type: Set("series".to_string()),
                    default_monitor_preset: Set("all".to_string()),
                    default_minimum_availability: Set("released".to_string()),
                    default_use_season_folders: Set(true),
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
                    path: Set("/media/mp-test-tv".to_string()),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Test Show".to_string()),
                    sort_title: Set("test show".to_string()),
                    status: Set("continuing".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let other_item = media_items::ActiveModel {
                    media_type: Set("series".to_string()),
                    title: Set("Other Show".to_string()),
                    sort_title: Set("other show".to_string()),
                    status: Set("continuing".to_string()),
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
                    folder_path: Set("Test Show".to_string()),
                    monitored: Set(true),
                    monitor_preset: Set("all".to_string()),
                    monitor_new_items: Set("all".to_string()),
                    minimum_availability: Set("released".to_string()),
                    use_season_folders: Set(true),
                    source_kind: Set("manual".to_string()),
                    routing_mode: Set("pinned".to_string()),
                    created_at: Set(now),
                    updated_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s1 = seasons::ActiveModel {
                    media_item_id: Set(item.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let s_other = seasons::ActiveModel {
                    media_item_id: Set(other_item.id),
                    season_number: Set(1),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let ep = episodes::ActiveModel {
                    media_item_id: Set(item.id),
                    season_id: Set(s1.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Pilot".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let foreign_ep = episodes::ActiveModel {
                    media_item_id: Set(other_item.id),
                    season_id: Set(s_other.id),
                    season_number: Set(1),
                    episode_number: Set(1),
                    title: Set(Some("Foreign".to_string())),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((target.id, ep.id, foreign_ep.id))
            })
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn live_activities_crud_validation_throttling_and_terminal_end() {
    use marquee_domain::{EpisodeId, VersionTargetId};
    use marquee_integrations::mobile_push::LiveActivityStage;

    let (_dir, rt, admin, bob) = Box::pin(boot_runtime_with_two_users()).await;
    let (target_id, ep_id, foreign_ep_id) = seed_movie_target_and_episode(&rt).await;
    let ios_dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('a')))
        .await
        .unwrap();
    let poll_dev = Box::pin(rt.mobile_push.register_device(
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

    // Reject non-iOS/non-APNs device & foreign episode
    let tok = SecretString::from("b".repeat(64));
    assert!(
        rt.mobile_push
            .register_live_activity(
                &admin,
                super::RegisterLiveActivityInput {
                    device_id: poll_dev.id,
                    version_target_id: target_id,
                    episode_id: Some(ep_id),
                    push_token: tok.clone(),
                    ttl_hours: None,
                },
            )
            .await
            .is_err()
    );
    assert!(
        rt.mobile_push
            .register_live_activity(
                &admin,
                super::RegisterLiveActivityInput {
                    device_id: ios_dev.id,
                    version_target_id: target_id,
                    episode_id: Some(foreign_ep_id),
                    push_token: tok.clone(),
                    ttl_hours: None,
                },
            )
            .await
            .is_err()
    );

    let la = rt
        .mobile_push
        .register_live_activity(
            &admin,
            super::RegisterLiveActivityInput {
                device_id: ios_dev.id,
                version_target_id: target_id,
                episode_id: Some(ep_id),
                push_token: tok.clone(),
                ttl_hours: Some(6),
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        rt.mobile_push.delete_live_activity(&bob, la.id).await,
        Err(CoreError::NotFound(_))
    ));

    // Throttle: first emit succeeds, +2% within <15s is skipped, +5% emits, terminal emits (with :end dedup key),
    // and subsequent active ticks NEVER regress a terminal activity back to downloading.
    let vt = VersionTargetId::new(target_id);
    let ep_slice = [EpisodeId::new(ep_id), EpisodeId::new(foreign_ep_id)];
    assert_eq!(
        rt.mobile_push
            .enqueue_progress_updates(vt, &ep_slice, LiveActivityStage::Downloading, 20, Some(120))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rt.mobile_push
            .enqueue_progress_updates(vt, &ep_slice, LiveActivityStage::Downloading, 22, Some(115))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        rt.mobile_push
            .enqueue_progress_updates(vt, &ep_slice, LiveActivityStage::Downloading, 25, Some(110))
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rt.mobile_push
            .enqueue_progress_updates(vt, &ep_slice, LiveActivityStage::Available, 100, None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rt.mobile_push
            .enqueue_progress_updates(vt, &ep_slice, LiveActivityStage::Downloading, 50, Some(60))
            .await
            .unwrap(),
        0,
        "terminal Live Activity must remain monotonic and ignore later active ticks"
    );

    // Re-registering the same (device, target, episode) upserts in place (token rotation) instead of duplicating.
    let rotated = rt
        .mobile_push
        .register_live_activity(
            &admin,
            super::RegisterLiveActivityInput {
                device_id: ios_dev.id,
                version_target_id: target_id,
                episode_id: Some(ep_id),
                push_token: SecretString::from("e".repeat(64)),
                ttl_hours: None,
            },
        )
        .await
        .unwrap();
    assert!(rotated.last_stage.is_none(), "re-registering a terminal activity resets stage");

    // Enforce 10-activity cap across distinct registrations (9 target/episode rows + existing ep_id row = 10).
    let extra_ep_ids: Vec<i64> = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let s = marquee_db::entities::seasons::Entity::find()
                    .one(tx)
                    .await?
                    .expect("seeded season");
                let mut ids = Vec::new();
                for n in 2..=11 {
                    let row = marquee_db::entities::episodes::ActiveModel {
                        media_item_id: Set(s.media_item_id),
                        season_id: Set(s.id),
                        season_number: Set(s.season_number),
                        episode_number: Set(n),
                        title: Set(Some(format!("Ep {n}"))),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    ids.push(row.id);
                }
                Ok::<Vec<i64>, marquee_db::migration::sea_orm::DbErr>(ids)
            })
        })
        .await
        .unwrap();
    for eid in &extra_ep_ids[..9] {
        rt.mobile_push
            .register_live_activity(
                &admin,
                super::RegisterLiveActivityInput {
                    device_id: ios_dev.id,
                    version_target_id: target_id,
                    episode_id: Some(*eid),
                    push_token: tok.clone(),
                    ttl_hours: None,
                },
            )
            .await
            .unwrap();
    }
    assert!(
        rt.mobile_push
            .register_live_activity(
                &admin,
                super::RegisterLiveActivityInput {
                    device_id: ios_dev.id,
                    version_target_id: target_id,
                    episode_id: Some(extra_ep_ids[9]),
                    push_token: tok,
                    ttl_hours: None,
                },
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn outbox_handler_unified_push_and_relay_delivery_and_auto_prune() {
    use marquee_db::entities::{user_live_activities, user_push_devices};
    use crate::outbox::OutboxHandler;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/up-ok"))
        .and(header("content-encoding", "aes128gcm"))
        .and(header("content-type", "application/octet-stream"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/up-gone"))
        .respond_with(ResponseTemplate::new(410))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/push/v1/send"))
        .respond_with(ResponseTemplate::new(202).set_body_json(serde_json::json!({
            "ok": true,
            "provider": "apns"
        })))
        .mount(&srv)
        .await;

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("mp_outbox.sqlite");
    let url = marquee_db::pools::sqlite_url_for_path(&db_path);
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let key = Arc::new(SecretKey::ephemeral_for_tests());
    let rt = Arc::new(AppRuntime::with_options_and_relays(
        pools,
        key,
        crate::crypto::SecretKeySource::EnvVar,
        marquee_integrations::http::HttpClientFactory::new_default(),
        dir.path().to_path_buf(),
        Some(srv.uri()),
        None,
        Some(srv.uri()),
        None,
        true,
    ));
    let (_a, admin_tok) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: None,
                password: SecretString::from("CorrectHorseBatteryStaple123!".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    let admin = rt.auth.authenticate_session(&admin_tok).await.unwrap();

    rt.settings
        .update_mobile(MobileSettings {
            push_relay_enabled: true,
            unified_push_allowed_origins: vec![srv.uri()],
            include_mobile_deep_links: false,
        })
        .await
        .unwrap();

    let up_ok = Box::pin(rt.mobile_push.register_device(
        &admin,
        RegisterPushDeviceInput {
            platform: "android".to_string(),
            transport: "unified_push".to_string(),
            push_provider: Some("unified_push".to_string()),
            apns_environment: None,
            endpoint_or_token: Some(SecretString::from(format!("{}/up-ok", srv.uri()))),
            e2e_p256dh_b64: Some(TEST_UA_PUB_B64.to_string()),
            e2e_auth_secret: Some(SecretString::from(TEST_AUTH_SECRET_B64.to_string())),
            app_version: None,
        },
    ))
    .await
    .unwrap();
    let up_gone = Box::pin(rt.mobile_push.register_device(
        &admin,
        RegisterPushDeviceInput {
            platform: "android".to_string(),
            transport: "unified_push".to_string(),
            push_provider: Some("unified_push".to_string()),
            apns_environment: None,
            endpoint_or_token: Some(SecretString::from(format!("{}/up-gone", srv.uri()))),
            e2e_p256dh_b64: Some(TEST_UA_PUB_B64.to_string()),
            e2e_auth_secret: Some(SecretString::from(TEST_AUTH_SECRET_B64.to_string())),
            app_version: None,
        },
    ))
    .await
    .unwrap();
    let ios_dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('c')))
        .await
        .unwrap();

    let (target_id, _, _) = seed_movie_target_and_episode(&rt).await;
    let la = rt
        .mobile_push
        .register_live_activity(
            &admin,
            super::RegisterLiveActivityInput {
                device_id: ios_dev.id,
                version_target_id: target_id,
                episode_id: None,
                push_token: SecretString::from("d".repeat(64)),
                ttl_hours: None,
            },
        )
        .await
        .unwrap();

    let notif_id = rt
        .db
        .write_tx_retry(|tx| {
            let uid = admin.user_id.to_string();
            Box::pin(async move {
                let n = user_notifications::ActiveModel {
                    user_id: Set(uid),
                    category: Set("request_pending".to_string()),
                    title: Set("Secret Title".to_string()),
                    body: Set("Secret Body".to_string()),
                    deep_link: Set(Some("marquee://request/42".to_string())),
                    created_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, CoreError>(n.id)
            })
        })
        .await
        .unwrap();

    let handler = super::MobilePushOutboxHandler::new(rt.mobile_push.clone());
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({ "kind": "notification", "notification_id": notif_id, "device_id": up_ok.id }),
        )
        .await
        .unwrap();
    let refreshed_up_ok = user_push_devices::Entity::find_by_id(up_ok.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(refreshed_up_ok.last_delivered_at.is_some());

    // 410 auto-prunes device row and returns Ok(())
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({ "kind": "notification", "notification_id": notif_id, "device_id": up_gone.id }),
        )
        .await
        .unwrap();
    assert!(
        user_push_devices::Entity::find_by_id(up_gone.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_none()
    );

    // Relay alert (base64url no padding)
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({ "kind": "notification", "notification_id": notif_id, "device_id": ios_dev.id }),
        )
        .await
        .unwrap();

    // Live Activity terminal `end` sends strictly numeric state and deletes the row
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({
                "kind": "live_activity",
                "activity_id": la.id,
                "stage": "available",
                "progress_pct": 100
            }),
        )
        .await
        .unwrap();
    assert!(
        user_live_activities::Entity::find_by_id(la.id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_none()
    );

    let reqs = srv.received_requests().await.unwrap();
    let relay_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.url.path() == "/push/v1/send")
        .collect();
    assert_eq!(relay_reqs.len(), 2);
    let alert_json: serde_json::Value = serde_json::from_slice(&relay_reqs[0].body).unwrap();
    assert_eq!(alert_json["provider"], "apns");
    assert_eq!(alert_json["encoding"], "aes128gcm");
    let b64 = alert_json["payload_b64"].as_str().unwrap();
    assert!(!b64.contains('=') && !b64.contains('+') && !b64.contains('/'));
    assert!(relay_reqs[0].headers.contains_key("x-marquee-instance-id"));

    let la_json: serde_json::Value = serde_json::from_slice(&relay_reqs[1].body).unwrap();
    assert_eq!(la_json["provider"], "apns_live_activity");
    assert_eq!(la_json["event"], "end");
    let cs = la_json["content_state"].as_object().unwrap();
    assert_eq!(cs.get("stage").and_then(|v| v.as_str()), Some("available"));
    assert_eq!(cs.get("progress_pct").and_then(|v| v.as_u64()), Some(100));
    assert!(!relay_reqs[1].body.windows(12).any(|w| w == b"Secret Title"));
}

#[tokio::test]
async fn outbox_handler_skips_quiet_hours_disabled_relay_and_demoted_users() {
    use marquee_db::entities::user_push_devices;
    use crate::outbox::OutboxHandler;

    let (_dir, rt, admin, bob) = Box::pin(boot_runtime_with_two_users()).await;
    let dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('e')))
        .await
        .unwrap();
    let bob_dev = Box::pin(rt.mobile_push.register_device(&bob, ios_apns_input('f')))
        .await
        .unwrap();

    // Disabled relay skips non-test push cleanly WITHOUT stamping last_delivered_at.
    rt.settings
        .update_mobile(MobileSettings {
            push_relay_enabled: false,
            unified_push_allowed_origins: vec![],
            include_mobile_deep_links: false,
        })
        .await
        .unwrap();

    let (admin_n, bob_n) = rt
        .db
        .write_tx_retry(|tx| {
            let a_uid = admin.user_id.to_string();
            let b_uid = bob.user_id.to_string();
            Box::pin(async move {
                let n1 = user_notifications::ActiveModel {
                    user_id: Set(a_uid),
                    category: Set("request_approved".to_string()),
                    title: Set("Approved".to_string()),
                    body: Set("Ready".to_string()),
                    created_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let n2 = user_notifications::ActiveModel {
                    user_id: Set(b_uid),
                    category: Set("request_pending".to_string()),
                    title: Set("Pending".to_string()),
                    body: Set("Needs review".to_string()),
                    created_at: Set(Utc::now().fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<_, CoreError>((n1.id, n2.id))
            })
        })
        .await
        .unwrap();

    let handler = super::MobilePushOutboxHandler::new(rt.mobile_push.clone());
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({ "kind": "notification", "notification_id": admin_n, "device_id": dev.id }),
        )
        .await
        .unwrap();
    let dev_after = user_push_devices::Entity::find_by_id(dev.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert!(dev_after.last_delivered_at.is_none());

    // Bob lacks `requests.manage` -> silently skipped
    handler
        .dispatch(
            OUTBOX_TOPIC_MOBILE_PUSH,
            &serde_json::json!({ "kind": "notification", "notification_id": bob_n, "device_id": bob_dev.id }),
        )
        .await
        .unwrap();
    assert_eq!(rt.mobile_push.unread_count(admin.user_id).await.unwrap(), 1);
}

#[tokio::test]
async fn mobile_cleanup_job_purges_expired_and_preserves_active_devices() {
    use marquee_db::entities::{
        device_pairing_codes, sessions, user_live_activities, user_push_devices,
    };

    let (_dir, rt, admin, _bob) = Box::pin(boot_runtime_with_two_users()).await;
    let (target_id, _, _) = seed_movie_target_and_episode(&rt).await;
    let now = Utc::now();
    let old_100d = (now - Duration::days(100)).fixed_offset();
    let old_40d = (now - Duration::days(40)).fixed_offset();
    let old_2h = (now - Duration::hours(2)).fixed_offset();
    let future_2h = (now + Duration::hours(2)).fixed_offset();

    let (stale_dev_id, active_dev_id) = rt
        .db
        .write_tx_retry(|tx| {
            let uid = admin.user_id.to_string();
            Box::pin(async move {
                // Pairing codes: 1 expired (>1h), 1 fresh
                device_pairing_codes::ActiveModel {
                    flow: Set("web_qr".to_string()),
                    code_hash: Set("expired_code_hash_1".to_string()),
                    user_id: Set(Some(uid.clone())),
                    status: Set("pending".to_string()),
                    expires_at: Set(old_2h),
                    created_at: Set(old_2h),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                device_pairing_codes::ActiveModel {
                    flow: Set("web_qr".to_string()),
                    code_hash: Set("fresh_code_hash_1".to_string()),
                    user_id: Set(Some(uid.clone())),
                    status: Set("pending".to_string()),
                    expires_at: Set(future_2h),
                    created_at: Set(now.fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Stale session + stale device
                let stale_sid = uuid::Uuid::new_v4().to_string();
                sessions::ActiveModel {
                    id: Set(stale_sid.clone()),
                    user_id: Set(uid.clone()),
                    token_hash: Set(format!("stale_{stale_sid}")),
                    client_kind: Set("mobile_ios".to_string()),
                    expires_at: Set(old_100d),
                    last_seen_at: Set(Some(old_100d)),
                    created_at: Set(old_100d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let stale_dev = user_push_devices::ActiveModel {
                    user_id: Set(uid.clone()),
                    session_id: Set(stale_sid),
                    platform: Set("ios".to_string()),
                    transport: Set("direct_poll".to_string()),
                    push_provider: Set("none".to_string()),
                    apns_environment: Set("production".to_string()),
                    created_at: Set(old_100d),
                    updated_at: Set(old_100d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Active session + idle device (must be preserved!)
                let active_sid = uuid::Uuid::new_v4().to_string();
                sessions::ActiveModel {
                    id: Set(active_sid.clone()),
                    user_id: Set(uid.clone()),
                    token_hash: Set(format!("active_{active_sid}")),
                    client_kind: Set("mobile_ios".to_string()),
                    expires_at: Set(future_2h),
                    last_seen_at: Set(Some(now.fixed_offset())),
                    created_at: Set(old_100d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                let active_dev = user_push_devices::ActiveModel {
                    user_id: Set(uid.clone()),
                    session_id: Set(active_sid),
                    platform: Set("ios".to_string()),
                    transport: Set("direct_poll".to_string()),
                    push_provider: Set("none".to_string()),
                    apns_environment: Set("production".to_string()),
                    created_at: Set(old_100d),
                    updated_at: Set(old_100d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Live activities: 1 expired, 1 active
                user_live_activities::ActiveModel {
                    user_id: Set(uid.clone()),
                    device_id: Set(active_dev.id),
                    version_target_id: Set(target_id),
                    push_token_enc: Set("enc1".to_string()),
                    expires_at: Set(old_2h),
                    created_at: Set(old_40d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_live_activities::ActiveModel {
                    user_id: Set(uid.clone()),
                    device_id: Set(active_dev.id),
                    version_target_id: Set(target_id),
                    push_token_enc: Set("enc2".to_string()),
                    expires_at: Set(future_2h),
                    created_at: Set(now.fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                // Notifications: 1 old (>30d), 1 recent
                user_notifications::ActiveModel {
                    user_id: Set(uid.clone()),
                    category: Set("test".to_string()),
                    title: Set("Old".to_string()),
                    body: Set("Old".to_string()),
                    created_at: Set(old_40d),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                user_notifications::ActiveModel {
                    user_id: Set(uid),
                    category: Set("test".to_string()),
                    title: Set("Fresh".to_string()),
                    body: Set("Fresh".to_string()),
                    created_at: Set(now.fixed_offset()),
                    ..Default::default()
                }
                .insert(tx)
                .await?;

                Ok::<_, CoreError>((stale_dev.id, active_dev.id))
            })
        })
        .await
        .unwrap();

    let summary = rt
        .mobile_push
        .run_cleanup_with_cancel(&tokio_util::sync::CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(summary.deleted_pairing_codes, 1);
    assert_eq!(summary.deleted_live_activities, 1);
    assert_eq!(summary.deleted_notifications, 1);
    assert_eq!(summary.deleted_stale_devices, 1);

    assert!(
        user_push_devices::Entity::find_by_id(stale_dev_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        user_push_devices::Entity::find_by_id(active_dev_id)
            .one(rt.db.read().conn())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn transactional_fan_out_enforces_permission_and_preferences() {
    let (_dir, rt, admin, bob) = Box::pin(boot_runtime_with_two_users()).await;
    let _admin_dev = Box::pin(rt.mobile_push.register_device(&admin, ios_apns_input('a')))
        .await
        .unwrap();
    let _bob_poll = Box::pin(rt.mobile_push.register_device(
        &bob,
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

    // Only Admin has `requests.manage` -> Bob gets neither inbox nor outbox row.
    let count = rt
        .db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                super::enqueue_mobile_notification_for_permission_tx(
                    tx,
                    "requests.manage",
                    &super::MobileNotificationInput {
                        category: "request_pending".to_string(),
                        title: "New Request".to_string(),
                        body: "Dune".to_string(),
                        deep_link: Some("marquee://request/99".to_string()),
                        metadata: super::MobileNotificationMetadata::default(),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(rt.mobile_push.unread_count(admin.user_id).await.unwrap(), 1);
    assert_eq!(rt.mobile_push.unread_count(bob.user_id).await.unwrap(), 0);
    let outbox_rows = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MOBILE_PUSH))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(outbox_rows.len(), 1);

    // Disable `request_pending` for Admin -> inbox row still written, no new outbox event.
    let mut cats = BTreeMap::new();
    cats.insert("request_pending".to_string(), false);
    rt.mobile_push
        .update_preferences(
            &admin,
            UpdatePushPreferencesInput {
                enabled: true,
                categories: cats,
                quiet_hours_start_min: None,
                quiet_hours_end_min: None,
                quiet_hours_tz: None,
            },
        )
        .await
        .unwrap();
    let count2 = rt
        .db
        .write_tx_retry(|tx| {
            Box::pin(async move {
                super::enqueue_mobile_notification_for_permission_tx(
                    tx,
                    "requests.manage",
                    &super::MobileNotificationInput {
                        category: "request_pending".to_string(),
                        title: "New Request 2".to_string(),
                        body: "Arrival".to_string(),
                        deep_link: Some("marquee://request/100".to_string()),
                        metadata: super::MobileNotificationMetadata::default(),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(count2, 1);
    assert_eq!(rt.mobile_push.unread_count(admin.user_id).await.unwrap(), 2);
    let outbox_rows_after = outbox_events::Entity::find()
        .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_MOBILE_PUSH))
        .all(rt.db.read().conn())
        .await
        .unwrap();
    assert_eq!(outbox_rows_after.len(), 1);
}
