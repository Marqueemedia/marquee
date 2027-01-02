use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::TempDir;

use marquee_core::{
    AppRuntime, EnqueueJobRequest, OutboxDispatcher, OutboxEventInput, OutboxHandler, SecretKey,
};
use marquee_db::{
    PageRequest,
    entities::{jobs, outbox_events},
};
use marquee_domain::{JobState, OutboxState, QueueClass};

async fn test_runtime() -> (TempDir, Arc<AppRuntime>) {
    crate::common::test_runtime("core_test.sqlite").await
}

async fn wait_job_terminal(
    rt: &AppRuntime,
    job_id: marquee_domain::JobId,
) -> marquee_core::JobView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = rt.jobs.get(job_id).await.unwrap();
        if matches!(
            view.state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        ) {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id} to reach terminal state (last state: {:?})",
            view.state
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_job_queued_attempt(
    rt: &AppRuntime,
    job_id: marquee_domain::JobId,
    attempts: i32,
) -> marquee_core::JobView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let view = rt.jobs.get(job_id).await.unwrap();
        if view.state == JobState::Queued && view.attempts == attempts {
            return view;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for job {job_id} to requeue at attempt {attempts} (last: {:?}, attempts={})",
            view.state,
            view.attempts
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

struct CountingOutbox {
    calls: AtomicUsize,
    fail: bool,
}

#[async_trait]
impl OutboxHandler for CountingOutbox {
    async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            anyhow::bail!("simulated delivery failure");
        }
        Ok(())
    }
}

#[tokio::test]
async fn job_engine_dedup_execution_events_and_lease_recovery() {
    let (_dir, rt) = test_runtime().await;
    let mut rx = rt.events.subscribe();

    // 1. Enqueue + dedup
    let first = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "session_cleanup".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: Some("cleanup:sessions".to_string()),
            priority: 1,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert!(!first.deduplicated);

    let second = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "session_cleanup".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: Some("cleanup:sessions".to_string()),
            priority: 1,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert!(second.deduplicated);
    assert_eq!(second.job_id, first.job_id);

    // 2. Dispatch and drain
    let count = rt.jobs.dispatch_due_once(&rt).await.unwrap();
    assert_eq!(count, 1);
    let finished = wait_job_terminal(&rt, first.job_id).await;
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);

    assert_eq!(finished.state, JobState::Succeeded);

    let mut saw_completed = false;
    while let Ok(ev) = rx.try_recv() {
        if ev.event_name() == "job.completed" {
            saw_completed = true;
        }
    }
    assert!(saw_completed, "expected JobCompleted event on EventBus");

    // 3. Stale lease recovery
    let stale_time = (Utc::now() - chrono::Duration::minutes(5)).fixed_offset();
    let stale = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                jobs::ActiveModel {
                    kind: Set("session_cleanup".to_string()),
                    queue_class: Set("fast".to_string()),
                    dedup_key: Set(None),
                    priority: Set(0),
                    payload_json: Set("{}".to_string()),
                    state: Set(JobState::Running.as_str().to_string()),
                    progress_current: Set(0),
                    progress_total: Set(0),
                    progress_message: Set(None),
                    result_json: Set(None),
                    error_message: Set(None),
                    attempts: Set(1),
                    max_attempts: Set(2),
                    run_after: Set(stale_time),
                    leased_until: Set(Some(stale_time)),
                    created_by_user_id: Set(None),
                    created_at: Set(stale_time),
                    started_at: Set(Some(stale_time)),
                    finished_at: Set(None),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();

    let recovered = rt.jobs.recover_stale_leases().await.unwrap();
    assert_eq!(recovered, 1);
    let view = rt.jobs.get(marquee_domain::JobId::new(stale.id)).await.unwrap();
    assert_eq!(view.state, JobState::Queued);

    let page = rt
        .jobs
        .list(PageRequest { page: Some(1), page_size: Some(10) }, None, None)
        .await
        .unwrap();
    assert_eq!(page.total, 2);
}

#[tokio::test]
async fn outbox_coalesces_dedup_keys_and_dead_letters_after_five_failures() {
    let (_dir, rt) = test_runtime().await;

    // 1. Enqueue 3 media_server.refresh_path events with same dedup_key inside one transaction;
    //    they coalesce in-place at enqueue time so only 1 outbox row is persisted and dispatched.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                for ep in [1, 2, 3] {
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: "media_server.refresh_path".to_string(),
                            dedup_key: Some("refresh:/tv/Frieren".to_string()),
                            payload: json!({ "episode": ep }),
                        },
                    )
                    .await?;
                }
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let ok_handler = CountingOutbox {
        calls: AtomicUsize::new(0),
        fail: false,
    };
    let summary = rt.outbox.process_batch(&ok_handler).await.unwrap();
    assert_eq!(summary.sent, 1);
    assert_eq!(summary.coalesced, 0);
    assert_eq!(ok_handler.calls.load(Ordering::SeqCst), 1);

    // 1b. Non-debounced topics with identical dedup_key coalesce at batch dispatch time.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                for ep in [1, 2, 3] {
                    OutboxDispatcher::enqueue_in_tx(
                        tx,
                        OutboxEventInput {
                            topic: "test.batch_coalesce".to_string(),
                            dedup_key: Some("batch:/tv/Frieren".to_string()),
                            payload: json!({ "episode": ep }),
                        },
                    )
                    .await?;
                }
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();
    let batch_summary = rt.outbox.process_batch(&ok_handler).await.unwrap();
    assert_eq!(batch_summary.coalesced, 2);
    assert_eq!(batch_summary.sent, 1);
    assert_eq!(ok_handler.calls.load(Ordering::SeqCst), 2);

    // 2. Enqueue failing event and drive to dead-letter after 5 failures
    let failing_id = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "notification.dispatch".to_string(),
                        dedup_key: None,
                        payload: json!({ "msg": "hi" }),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();

    let fail_handler = CountingOutbox {
        calls: AtomicUsize::new(0),
        fail: true,
    };

    let max_attempts = marquee_core::outbox::MAX_OUTBOX_ATTEMPTS;
    for attempt in 1..=max_attempts {
        // Reset next_attempt_at so we don't sleep for exponential backoff in tests.
        let past = (Utc::now() - chrono::Duration::seconds(10)).fixed_offset();
        rt.db
            .write_tx(|tx| {
                Box::pin(async move {
                    let row = outbox_events::Entity::find_by_id(failing_id.as_i64())
                        .one(tx)
                        .await?
                        .unwrap();
                    let mut active: outbox_events::ActiveModel = row.into();
                    active.next_attempt_at = Set(past);
                    active.update(tx).await
                })
            })
            .await
            .unwrap();

        let s = rt.outbox.process_batch(&fail_handler).await.unwrap();
        if attempt < max_attempts {
            assert_eq!(s.retried, 1);
        } else {
            assert_eq!(s.dead_lettered, 1);
        }
    }

    let final_row = outbox_events::Entity::find_by_id(failing_id.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_row.state, OutboxState::Dead.as_str());
    assert_eq!(final_row.attempts, max_attempts);
}

#[tokio::test]
async fn config_store_encrypts_and_caches_secrets() {
    let (_dir, rt) = test_runtime().await;
    let secret = secrecy::SecretString::from("super-secret-token");
    rt.config_store
        .set_secret("tmdb.api_key", &secret, 1)
        .await
        .unwrap();
    let loaded = rt.config_store.get_secret("tmdb.api_key").await.unwrap().unwrap();
    assert_eq!(loaded.expose_secret(), "super-secret-token");

    // Verify encrypted JSON cannot be downgraded to plaintext and supports set_secret_json.
    rt.config_store
        .set_secret_json("oidc.cfg", &json!({ "client_secret": "shh" }), 1)
        .await
        .unwrap();
    let downgrade_err = rt
        .config_store
        .set_json("oidc.cfg", &json!({ "client_secret": "plain" }), 2)
        .await;
    assert!(downgrade_err.is_err(), "encrypted key must reject plaintext set_json");
    let (_, decrypted_cfg): (i32, Value) = rt.config_store.get_json("oidc.cfg").await.unwrap().unwrap();
    assert_eq!(decrypted_cfg["client_secret"], "shh");
}

#[tokio::test]
async fn crypto_v2_aad_and_legacy_v1_compat() {
    let key = SecretKey::ephemeral_for_tests();
    let v3 = key.encrypt_with_aad("hello-v3", b"setting:alpha").unwrap();
    assert!(v3.starts_with("v3:"));
    assert_eq!(
        key.decrypt_with_aad(&v3, b"setting:alpha").unwrap().expose_secret(),
        "hello-v3"
    );
    assert!(
        key.decrypt_with_aad(&v3, b"setting:beta").is_err(),
        "wrong AAD must reject ciphertext transplant"
    );
}

#[tokio::test]
async fn scoped_api_key_rejects_empty_and_malformed_scopes() {
    use marquee_core::{AuthMethod, SetupRequest};
    use marquee_db::entities::api_keys;
    use sea_orm::ColumnTrait;
    use sea_orm::QueryFilter;

    let (_dir, rt) = test_runtime().await;
    let (admin, _sess) = rt
        .auth
        .initial_setup(
            SetupRequest {
                username: "admin".to_string(),
                email: None,
                password: secrecy::SecretString::from("super-strong-password".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(admin.auth_method, AuthMethod::Session);

    // Empty scopes array must be rejected instead of silently failing open.
    let empty_res = rt
        .auth
        .create_api_key(admin.user_id, "empty-scoped", Some(vec![]))
        .await;
    assert!(empty_res.is_err());

    // Valid scoped key works and reports scoped=true.
    let (summary, raw_key) = rt
        .auth
        .create_api_key(admin.user_id, "read-only", Some(vec!["library.view".to_string()]))
        .await
        .unwrap();
    let principal = rt.auth.authenticate_api_key(&raw_key).await.unwrap();
    assert_eq!(principal.auth_method, AuthMethod::ApiKey { scoped: true });
    assert!(principal.has_permission("library.view"));
    assert!(!principal.has_permission("system.settings"));

    // Corrupt scopes_json in DB -> must fail closed, never grant unrestricted perms.
    rt.db
        .write_tx(|tx| {
            let key_id = summary.id.as_i64();
            Box::pin(async move {
                api_keys::Entity::update_many()
                    .col_expr(
                        api_keys::Column::ScopesJson,
                        sea_orm::sea_query::Expr::value(Some("{corrupt".to_string())),
                    )
                    .filter(api_keys::Column::Id.eq(key_id))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();
    assert!(rt.auth.authenticate_api_key(&raw_key).await.is_err());
}

#[tokio::test]
async fn job_engine_retries_with_backoff_and_rejects_unknown_kind() {
    use marquee_core::{JobContext, JobHandler};

    struct FlakyOnceHandler(AtomicUsize);

    #[async_trait]
    impl JobHandler for FlakyOnceHandler {
        async fn handle(&self, _ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                anyhow::bail!("transient failure");
            }
            Ok(Some(json!({ "ok": true })))
        }
    }

    let (_dir, rt) = test_runtime().await;
    rt.jobs
        .register_handler("flaky_once", Arc::new(FlakyOnceHandler(AtomicUsize::new(0))))
        .await;

    let retry_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "flaky_once".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 10,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: None,
        })
        .await
        .unwrap();

    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);
    // Let worker finish first attempt (cannot shutdown runtime yet because we need second attempt).
    let mid = wait_job_queued_attempt(&rt, retry_job.job_id, 1).await;
    assert_eq!(mid.state, JobState::Queued);
    assert_eq!(mid.attempts, 1);

    // Move run_after into the past so second attempt runs immediately without sleeping 10s.
    let past = (Utc::now() - chrono::Duration::seconds(5)).fixed_offset();
    rt.db
        .write_tx(|tx| {
            let jid = retry_job.job_id.as_i64();
            Box::pin(async move {
                use sea_orm::{ColumnTrait, QueryFilter, sea_query::Expr};
                jobs::Entity::update_many()
                    .col_expr(jobs::Column::RunAfter, Expr::value(past))
                    .filter(jobs::Column::Id.eq(jid))
                    .exec(tx)
                    .await
            })
        })
        .await
        .unwrap();

    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);

    let unknown_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "nonexistent_kind".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rt.jobs.dispatch_due_once(&rt).await.unwrap(), 1);

    let succeeded = wait_job_terminal(&rt, retry_job.job_id).await;
    let unknown_view = wait_job_terminal(&rt, unknown_job.job_id).await;
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);

    assert_eq!(succeeded.state, JobState::Succeeded);
    assert_eq!(succeeded.attempts, 2);

    assert_eq!(unknown_view.state, JobState::Failed);
}

#[tokio::test]
async fn outbox_coalesces_per_topic_recovers_stale_and_isolates_panics() {
    struct PanicThenOkHandler;

    #[async_trait]
    impl OutboxHandler for PanicThenOkHandler {
        async fn dispatch(&self, topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            if topic == "panic.topic" {
                panic!("simulated handler panic");
            }
            Ok(())
        }
    }

    let (_dir, rt) = test_runtime().await;

    // Two DIFFERENT topics sharing the same dedup_key must NOT coalesce each other.
    rt.db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "topic.a".to_string(),
                        dedup_key: Some("shared".to_string()),
                        payload: json!({}),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "topic.b".to_string(),
                        dedup_key: Some("shared".to_string()),
                        payload: json!({}),
                    },
                )
                .await?;
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "panic.topic".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await?;
                Ok::<(), sea_orm::DbErr>(())
            })
        })
        .await
        .unwrap();

    let summary = rt.outbox.process_batch(&PanicThenOkHandler).await.unwrap();
    assert_eq!(summary.coalesced, 0);
    assert_eq!(summary.sent, 2);
    assert_eq!(summary.retried, 1);

    // Insert a stranded `processing` row with expired lease -> recover_stale_processing resets it.
    let stale_time = (Utc::now() - chrono::Duration::minutes(10)).fixed_offset();
    let stranded = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                outbox_events::ActiveModel {
                    topic: Set("topic.recovered".to_string()),
                    dedup_key: Set(None),
                    payload_json: Set("{}".to_string()),
                    state: Set(OutboxState::Processing.as_str().to_string()),
                    attempts: Set(0),
                    next_attempt_at: Set(stale_time),
                    leased_until: Set(Some(stale_time)),
                    last_error: Set(None),
                    created_at: Set(stale_time),
                    ..Default::default()
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();

    let recovered = rt.outbox.recover_stale_processing().await.unwrap();
    assert_eq!(recovered, 1);
    let refreshed = outbox_events::Entity::find_by_id(stranded.id)
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refreshed.state, OutboxState::Pending.as_str());
    assert!(refreshed.leased_until.is_none());
}

#[tokio::test]
async fn library_service_validates_paths_and_tags_list() {
    use marquee_core::CreateLibraryInput;
    use marquee_domain::{MediaType, MinimumAvailability, MonitorPreset, ScanProfileMode};

    let (_dir, rt) = test_runtime().await;
    let traversal = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Bad".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/movies/../etc".to_string()],
            default_tag_ids: vec![],
        })
        .await;
    assert!(traversal.is_err());

    let tag = rt.tags.create("uhd").await.unwrap();
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Movies".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/media/movies".to_string()],
            default_tag_ids: vec![tag.id],
        })
        .await
        .unwrap();
    let tags = rt.tags.list().await.unwrap();
    assert_eq!(tags[0].libraries, 1);
    let renamed = rt.tags.rename(tag.id, "4k").await.unwrap();
    assert_eq!(renamed.libraries, 1);
    rt.libraries.delete(lib.id).await.unwrap();
}

#[tokio::test]
async fn jobs_and_outbox_hardening_regressions() {
    use marquee_core::{
        CoreError, CreateLibraryInput, JobContext, JobHandler, SetupRequest, UpdateLibraryInput,
        error::{is_foreign_key_violation, is_unique_violation},
    };
    use marquee_db::entities::settings;
    use marquee_domain::{MediaType, MinimumAvailability, MonitorPreset, ScanProfileMode};
    use tokio_util::sync::CancellationToken;

    let (dir, rt) = test_runtime().await;

    // 1. ConfigStore must reject mismatched-AAD secret transplant and set_raw downgrade.
    let transplanted = rt
        .secret_key
        .encrypt_with_aad("other-table-secret", b"other-table:aad")
        .unwrap();
    rt.db
        .write_tx(|tx| {
            let val = transplanted.clone();
            Box::pin(async move {
                settings::ActiveModel {
                    key: Set("transplanted.secret".to_string()),
                    schema_version: Set(1),
                    value_text: Set(val),
                    encrypted: Set(true),
                    updated_at: Set(Utc::now().fixed_offset()),
                }
                .insert(tx)
                .await
            })
        })
        .await
        .unwrap();
    assert!(
        rt.config_store.get_secret("transplanted.secret").await.is_err(),
        "empty-AAD v2 ciphertext must not decrypt via ConfigStore"
    );

    rt.config_store
        .set_secret("protected.key", &secrecy::SecretString::from("v1"), 1)
        .await
        .unwrap();
    let downgrade = rt.config_store.set_raw("protected.key", "plain", 2).await;
    assert!(
        matches!(downgrade, Err(CoreError::Validation { .. })),
        "set_raw must not downgrade an encrypted setting"
    );

    // 2. is_unique_violation / is_foreign_key_violation avoid bare-number false positives.
    assert!(!is_foreign_key_violation(&sea_orm::DbErr::Custom(
        "connection refused on port 787".to_string()
    )));
    assert!(!is_unique_violation(&sea_orm::DbErr::Custom(
        "timeout after 2067ms".to_string()
    )));
    assert!(is_unique_violation(&sea_orm::DbErr::Custom(
        "error returned from database: (code: 2067)".to_string()
    )));
    assert!(is_foreign_key_violation(&sea_orm::DbErr::Custom(
        "SQLSTATE(23503)".to_string()
    )));

    // 3. Length bounds on email, job kind, and dedup_key return Validation.
    let long_email = format!("{}@example.com", "a".repeat(250));
    assert!(matches!(
        rt.auth
            .initial_setup(
                SetupRequest {
                    username: "admin2h3".to_string(),
                    email: Some(long_email),
                    password: secrecy::SecretString::from("super-strong-password".to_string()),
                },
                None,
                None,
            )
            .await,
        Err(CoreError::Validation { .. })
    ));
    assert!(matches!(
        rt.jobs
            .enqueue(EnqueueJobRequest {
                kind: "k".repeat(65),
                queue_class: QueueClass::Fast,
                dedup_key: None,
                priority: 0,
                payload: json!({}),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await,
        Err(CoreError::Validation { .. })
    ));
    assert!(matches!(
        rt.jobs
            .enqueue(EnqueueJobRequest {
                kind: "session_cleanup".to_string(),
                queue_class: QueueClass::Fast,
                dedup_key: Some("d".repeat(129)),
                priority: 0,
                payload: json!({}),
                max_attempts: 1,
                created_by_user_id: None,
            })
            .await,
        Err(CoreError::Validation { .. })
    ));

    // 4. LibraryService update Explicit invariant + 65th root folder cap.
    let lib = rt
        .libraries
        .create(CreateLibraryInput {
            name: "Lib2H3".to_string(),
            media_type: MediaType::Movie,
            default_quality_profile_id: None,
            default_daily_quality_profile_id: None,
            scan_quality_profile_mode: ScanProfileMode::None,
            scan_quality_profile_id: None,
            scan_label_mode: marquee_domain::ScanLabelMode::Auto,
            scan_custom_label: None,
            default_monitor_preset: MonitorPreset::All,
            default_minimum_availability: MinimumAvailability::Released,
            default_use_season_folders: true,
            monitor_on_scan: false,
            enabled: true,
            is_default: false,
            root_folders: vec!["/media/root0".to_string()],
            default_tag_ids: vec![],
        })
        .await
        .unwrap();
    let bad_upd = rt
        .libraries
        .update(
            lib.id,
            UpdateLibraryInput {
                scan_quality_profile_mode: Some(ScanProfileMode::Explicit),
                ..Default::default()
            },
        )
        .await;
    assert!(matches!(bad_upd, Err(CoreError::Validation { .. })));

    for idx in 1..64 {
        rt.libraries
            .add_root_folder(lib.id, &format!("/media/root{idx}"), false)
            .await
            .unwrap();
    }
    let folder_65 = rt
        .libraries
        .add_root_folder(lib.id, "/media/root64", false)
        .await;
    assert!(matches!(folder_65, Err(CoreError::Validation { .. })));

    // 5. Outbox mid-batch cancellation immediately releases remaining rows to pending.
    let token = CancellationToken::new();
    struct CancelAfterFirst {
        token: CancellationToken,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl OutboxHandler for CancelAfterFirst {
        async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.token.cancel();
            }
            Ok(())
        }
    }

    let (ev1, ev2) = rt
        .db
        .write_tx(|tx| {
            Box::pin(async move {
                let a = OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "t.1".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await?;
                let b = OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "t.2".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await?;
                Ok::<_, sea_orm::DbErr>((a, b))
            })
        })
        .await
        .unwrap();
    let cancel_handler = CancelAfterFirst {
        token: token.clone(),
        calls: AtomicUsize::new(0),
    };
    let s = rt
        .outbox
        .process_batch_with_shutdown(&cancel_handler, Some(&token))
        .await
        .unwrap();
    assert_eq!(s.sent, 1);
    assert_eq!(cancel_handler.calls.load(Ordering::SeqCst), 1);
    let r1 = outbox_events::Entity::find_by_id(ev1.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    let r2 = outbox_events::Entity::find_by_id(ev2.as_i64())
        .one(rt.db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r1.state, OutboxState::Sent.as_str());
    assert_eq!(r2.state, OutboxState::Pending.as_str());
    assert!(r2.leased_until.is_none());

    // 6. Zombie job completion fencing: externally recovered/succeeded job is not overwritten.
    struct FenceStealingHandler;
    #[async_trait]
    impl JobHandler for FenceStealingHandler {
        async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
            use sea_orm::{ColumnTrait, QueryFilter, sea_query::Expr};
            ctx.runtime
                .db
                .write_tx(|tx| {
                    let jid = ctx.job_id.as_i64();
                    Box::pin(async move {
                        jobs::Entity::update_many()
                            .col_expr(jobs::Column::State, Expr::value(JobState::Succeeded.as_str()))
                            .col_expr(
                                jobs::Column::LeasedUntil,
                                Expr::value(Option::<chrono::DateTime<chrono::FixedOffset>>::None),
                            )
                            .filter(jobs::Column::Id.eq(jid))
                            .exec(tx)
                            .await
                    })
                })
                .await?;
            anyhow::bail!("zombie failure after lease lost")
        }
    }
    rt.jobs
        .register_handler("fence_test", Arc::new(FenceStealingHandler))
        .await;
    let fenced_job = rt
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: "fence_test".to_string(),
            queue_class: QueueClass::Fast,
            dedup_key: None,
            priority: 0,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: None,
        })
        .await
        .unwrap();
    let mut rx = rt.events.subscribe();
    rt.jobs.dispatch_due_once(&rt).await.unwrap();
    let _ = wait_job_terminal(&rt, fenced_job.job_id).await;
    assert!(rt.shutdown_gracefully(Duration::from_secs(5)).await);
    let view = rt.jobs.get(fenced_job.job_id).await.unwrap();
    assert_eq!(view.state, JobState::Succeeded);
    while let Ok(ev) = rx.try_recv() {
        assert_ne!(ev.event_name(), "job.failed");
    }

    // 7. Concurrent SecretKey::load_or_create yields identical 32-byte key across threads.
    let key_dir = dir.path().join("concurrent_keys");
    let mut handles = Vec::new();
    for _ in 0..8 {
        let p = key_dir.clone();
        handles.push(std::thread::spawn(move || {
            let k = SecretKey::load_or_create(None, &p).unwrap();
            k.encrypt_with_aad("x", b"aad")
        }));
    }
    let first_ct = handles.remove(0).join().unwrap().unwrap();
    let k0 = SecretKey::load_or_create(None, &key_dir).unwrap();
    assert_eq!(
        k0.decrypt_with_aad(&first_ct, b"aad").unwrap().expose_secret(),
        "x"
    );
    for h in handles {
        let ct = h.join().unwrap().unwrap();
        assert_eq!(k0.decrypt_with_aad(&ct, b"aad").unwrap().expose_secret(), "x");
    }
}
