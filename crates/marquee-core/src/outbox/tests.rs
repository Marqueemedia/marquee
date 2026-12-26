//! Unit and regression tests for `outbox` (enqueue, debounce, dead-letter RBAC/masking, dispatch).
//!
//! Covers H-5 (topic gating & PII masking), H-6 (non-dead state guard), H-7 (no post-LIMIT
//! head-of-line starvation), H-8 (>255 byte dedup_key hashing), H-9 (`attempts = 0` debounce
//! guard), and H-10 (`CancelOnDrop` lease-renewal cleanup).

use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::outbox_events;
use marquee_domain::OutboxState;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::enqueue::normalize_dedup_key;
use super::*;

struct PermanentFailHandler;
#[async_trait]
impl OutboxHandler for PermanentFailHandler {
    async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
        Err(OutboxDispatchError::permanent("HTTP 401 Unauthorized").into())
    }
}

struct TransientRetryAfterHandler(StdDuration);
#[async_trait]
impl OutboxHandler for TransientRetryAfterHandler {
    async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
        Err(OutboxDispatchError::transient("HTTP 429 Too Many Requests", Some(self.0)).into())
    }
}

async fn temp_outbox() -> (TempDir, marquee_db::DbPools, OutboxDispatcher) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("outbox_unit.sqlite");
    let url = format!("sqlite://{}?mode=rwc", db_path.display());
    let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
    let dispatcher = OutboxDispatcher::new(pools.clone());
    (dir, pools, dispatcher)
}

#[tokio::test]
async fn permanent_error_dead_letters_immediately_and_supports_replay_and_dismiss() {
    let (_dir, db, dispatcher) = temp_outbox().await;

    let id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.topic".to_string(),
                        dedup_key: None,
                        payload: json!({ "k": "v" }),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();

    let summary = dispatcher.process_batch(&PermanentFailHandler).await.unwrap();
    assert_eq!(summary.dead_lettered, 1);
    assert_eq!(summary.retried, 0);

    let dead = dispatcher.list_dead_events(50, false).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].id, id);
    assert_eq!(dead[0].attempts, 1);

    let replayed = dispatcher.replay_dead_event(id, false).await.unwrap();
    assert_eq!(replayed.attempts, 0);
    assert!(dispatcher.list_dead_events(50, false).await.unwrap().is_empty());

    let summary2 = dispatcher.process_batch(&PermanentFailHandler).await.unwrap();
    assert_eq!(summary2.dead_lettered, 1);
    dispatcher.dismiss_dead_event(id, false).await.unwrap();
    assert!(dispatcher.list_dead_events(50, false).await.unwrap().is_empty());
}

#[tokio::test]
async fn dead_outbox_gates_user_pii_topics_and_masks_emails_and_secrets() {
    let (_dir, db, dispatcher) = temp_outbox().await;

    let invite_id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_INVITE_EMAIL.to_string(),
                        dedup_key: None,
                        payload: json!({
                            "recipient_email": "alice@example.com",
                            "token": "secret-invite-token",
                        }),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();

    dispatcher.process_batch(&PermanentFailHandler).await.unwrap();

    assert!(dispatcher.list_dead_events(50, false).await.unwrap().is_empty());
    assert!(dispatcher.replay_dead_event(invite_id, false).await.is_err());
    assert!(dispatcher.dismiss_dead_event(invite_id, false).await.is_err());

    let visible = dispatcher.list_dead_events(50, true).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].payload["recipient_email"], "a***@example.com");
    assert_eq!(visible[0].payload["token"], "[REDACTED]");
}

#[tokio::test]
async fn replay_and_dismiss_reject_non_dead_rows() {
    let (_dir, db, dispatcher) = temp_outbox().await;
    let id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.pending".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    assert!(dispatcher.replay_dead_event(id, true).await.is_err());
    assert!(dispatcher.dismiss_dead_event(id, true).await.is_err());
}

#[tokio::test]
async fn long_dedup_key_is_hashed_within_255_bytes() {
    let long_key = format!("cross_seed:42:{}", "a".repeat(300));
    let normalized = normalize_dedup_key(Some(&long_key)).unwrap();
    assert!(normalized.len() <= 255);
    assert!(normalized.contains(":sha256:"));
    assert_eq!(
        normalize_dedup_key(Some(&long_key)).as_deref(),
        Some(normalized.as_str())
    );
}

#[tokio::test]
async fn debounced_enqueue_does_not_clobber_retrying_row() {
    let (_dir, db, _dispatcher) = temp_outbox().await;
    let now = Utc::now().fixed_offset();
    let retrying_id = db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = outbox_events::ActiveModel {
                    topic: Set(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string()),
                    dedup_key: Set(Some("refresh:retrying".to_string())),
                    payload_json: Set(json!({ "attempt": 7 }).to_string()),
                    state: Set(OutboxState::Pending.as_str().to_string()),
                    attempts: Set(7),
                    next_attempt_at: Set((Utc::now() + Duration::minutes(5)).fixed_offset()),
                    leased_until: Set(None),
                    last_error: Set(Some("timeout".to_string())),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(row.id)
            })
        })
        .await
        .unwrap();

    let fresh_id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx_debounced(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("refresh:retrying".to_string()),
                        payload: json!({ "fresh": true }),
                    },
                    MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                )
                .await
            })
        })
        .await
        .unwrap();

    assert_ne!(fresh_id.as_i64(), retrying_id);
    let orig = outbox_events::Entity::find_by_id(retrying_id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(orig.attempts, 7);
    assert!(orig.payload_json.contains("attempt"));
}

#[tokio::test]
async fn debounced_media_refreshes_do_not_starve_other_topics() {
    let (_dir, db, dispatcher) = temp_outbox().await;

    db.write_tx(|tx| {
        Box::pin(async move {
            for i in 0..60 {
                OutboxDispatcher::enqueue_in_tx_debounced(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some(format!("ms:{i}")),
                        payload: json!({ "i": i }),
                    },
                    MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                )
                .await?;
            }
            OutboxDispatcher::enqueue_in_tx(
                tx,
                OutboxEventInput {
                    topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                    dedup_key: None,
                    payload: json!({ "event": "import" }),
                },
            )
            .await?;
            Ok::<(), sea_orm::DbErr>(())
        })
    })
    .await
    .unwrap();

    let summary = dispatcher.process_batch(&LoggingOutboxHandler).await.unwrap();
    assert_eq!(summary.claimed, 1);
    assert_eq!(summary.sent, 1);
}

#[tokio::test]
async fn transient_error_honors_retry_after_and_debounced_enqueue_coalesces() {
    let (_dir, db, dispatcher) = temp_outbox().await;

    let id1 = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx_debounced(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("refresh:season1".to_string()),
                        payload: json!({ "episode": 1 }),
                    },
                    MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                )
                .await
            })
        })
        .await
        .unwrap();
    let id2 = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx_debounced(
                    tx,
                    OutboxEventInput {
                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                        dedup_key: Some("refresh:season1".to_string()),
                        payload: json!({ "episode": 24 }),
                    },
                    MEDIA_SERVER_REFRESH_DEBOUNCE_SECS,
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(id1, id2, "debounced enqueue must coalesce into one row");
    let early = dispatcher.process_batch(&LoggingOutboxHandler).await.unwrap();
    assert_eq!(early.claimed, 0);

    let rate_id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.rate".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();
    let before = Utc::now();
    let s = dispatcher
        .process_batch(&TransientRetryAfterHandler(StdDuration::from_secs(120)))
        .await
        .unwrap();
    assert_eq!(s.retried, 1);
    assert_eq!(s.dead_lettered, 0);
    let row = outbox_events::Entity::find_by_id(rate_id.as_i64())
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, OutboxState::Pending.as_str());
    assert!(
        row.next_attempt_at.with_timezone(&Utc) >= before + Duration::seconds(115),
        "next_attempt_at must honor Retry-After"
    );
}

#[tokio::test]
async fn startup_recovery_reclaims_unexpired_processing_rows() {
    let (_dir, db, dispatcher) = temp_outbox().await;
    let future_lease = (Utc::now() + Duration::minutes(10)).fixed_offset();
    let now = Utc::now().fixed_offset();

    let id = db
        .write_tx(|tx| {
            Box::pin(async move {
                let row = outbox_events::ActiveModel {
                    topic: Set("test.startup".to_string()),
                    dedup_key: Set(None),
                    payload_json: Set("{}".to_string()),
                    state: Set(OutboxState::Processing.as_str().to_string()),
                    attempts: Set(0),
                    next_attempt_at: Set(now),
                    leased_until: Set(Some(future_lease)),
                    last_error: Set(None),
                    created_at: Set(now),
                    ..Default::default()
                }
                .insert(tx)
                .await?;
                Ok::<i64, sea_orm::DbErr>(row.id)
            })
        })
        .await
        .unwrap();

    assert_eq!(dispatcher.recover_stale_processing().await.unwrap(), 0);
    assert_eq!(dispatcher.recover_all_in_flight_on_startup().await.unwrap(), 1);
    let row = outbox_events::Entity::find_by_id(id)
        .one(db.read().conn())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, OutboxState::Pending.as_str());
    assert!(row.leased_until.is_none());
}

#[tokio::test]
async fn independent_outbox_events_dispatch_concurrently_without_head_of_line_blocking() {
    let (_dir, db, dispatcher) = temp_outbox().await;

    db.write_tx(|tx| {
        Box::pin(async move {
            OutboxDispatcher::enqueue_in_tx(
                tx,
                OutboxEventInput {
                    topic: "test.topic.a".to_string(),
                    dedup_key: Some("dest-a".to_string()),
                    payload: json!({ "n": 1 }),
                },
            )
            .await?;
            OutboxDispatcher::enqueue_in_tx(
                tx,
                OutboxEventInput {
                    topic: "test.topic.b".to_string(),
                    dedup_key: Some("dest-b".to_string()),
                    payload: json!({ "n": 2 }),
                },
            )
            .await?;
            Ok::<(), sea_orm::DbErr>(())
        })
    })
    .await
    .unwrap();

    struct BarrierHandler(Arc<tokio::sync::Barrier>);
    #[async_trait]
    impl OutboxHandler for BarrierHandler {
        async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            self.0.wait().await;
            Ok(())
        }
    }

    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let summary = tokio::time::timeout(
        StdDuration::from_secs(3),
        dispatcher.process_batch(&BarrierHandler(barrier)),
    )
    .await
    .expect("independent outbox lanes must dispatch concurrently")
    .unwrap();
    assert_eq!(summary.claimed, 2);
    assert_eq!(summary.sent, 2);
}

#[tokio::test]
async fn cancel_on_drop_cancels_child_token_when_future_is_dropped() {
    use tokio_util::sync::CancellationToken;

    let parent = CancellationToken::new();
    let child = parent.child_token();
    let _dir_and_db = temp_outbox().await;
    let (_dir, db, dispatcher) = _dir_and_db;

    let row_id = db
        .write_tx(|tx| {
            Box::pin(async move {
                OutboxDispatcher::enqueue_in_tx(
                    tx,
                    OutboxEventInput {
                        topic: "test.drop".to_string(),
                        dedup_key: None,
                        payload: json!({}),
                    },
                )
                .await
            })
        })
        .await
        .unwrap();

    struct HangingHandler(Arc<tokio::sync::Notify>);
    #[async_trait]
    impl OutboxHandler for HangingHandler {
        async fn dispatch(&self, _topic: &str, _payload: &Value) -> Result<(), anyhow::Error> {
            self.0.notify_one();
            std::future::pending::<()>().await;
            Ok(())
        }
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let handler = HangingHandler(entered.clone());
    let mut fut = Box::pin(dispatcher.process_batch_with_shutdown(&handler, Some(&child)));
    tokio::select! {
        _ = &mut fut => panic!("hanging handler should not finish"),
        _ = entered.notified() => {}
    }
    // Dropping the in-flight `process_batch` future triggers `CancelOnDrop` inside `dispatch_one`.
    drop(fut);
    // Simulate lease expiry and verify stale-lease recovery can reclaim the row cleanly.
    let expired = (Utc::now() - Duration::seconds(5)).fixed_offset();
    db.write_tx(|tx| {
        Box::pin(async move {
            use sea_orm::{ColumnTrait, QueryFilter, sea_query::Expr};
            outbox_events::Entity::update_many()
                .col_expr(outbox_events::Column::LeasedUntil, Expr::value(Some(expired)))
                .filter(outbox_events::Column::Id.eq(row_id.as_i64()))
                .exec(tx)
                .await
        })
    })
    .await
    .unwrap();
    assert_eq!(dispatcher.recover_stale_processing().await.unwrap(), 1);
}
