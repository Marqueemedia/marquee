//! Transactional outbox consumer for `OUTBOX_TOPIC_NOTIFICATION_DISPATCH`.
//!
//! Owns [`NotificationOutboxHandler`], translating outbox JSON payloads into
//! [`NotificationPayload`] instances and handling partial multi-channel failure recovery
//! (re-enqueueing targeted transient retries and recording permanent dead-letter rows).
//! Does *not* own channel CRUD or encryption (`service.rs`).

use async_trait::async_trait;
use chrono::Utc;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use marquee_db::entities::notification_channels;
use marquee_integrations::notifications::{NotificationEvent, NotificationPayload};

use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_NOTIFICATION_DISPATCH;
use crate::outbox::{OutboxDispatchError, OutboxHandler};

use super::service::NotificationService;
use super::types::DetailedNotificationOutcome;

/// Outbox consumer for `OUTBOX_TOPIC_NOTIFICATION_DISPATCH`.
pub struct NotificationOutboxHandler {
    service: NotificationService,
}

impl NotificationOutboxHandler {
    pub fn new(service: NotificationService) -> Self {
        Self { service }
    }

    fn derive_deep_link(event: NotificationEvent, payload: &Value) -> Option<String> {
        let pos = |key: &str| {
            payload
                .get(key)
                .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                .filter(|&id| id > 0)
        };
        match event {
            NotificationEvent::RequestPending
            | NotificationEvent::RequestApproved
            | NotificationEvent::RequestDeclined
            | NotificationEvent::RequestAvailable => {
                pos("request_id").map(|id| format!("marquee://request/{id}"))
            }
            NotificationEvent::IssueCreated | NotificationEvent::IssueResolved => {
                pos("issue_id").map(|id| format!("marquee://issue/{id}"))
            }
            NotificationEvent::DownloadFailed => Some("marquee://queue".to_string()),
            NotificationEvent::Grab
            | NotificationEvent::Import
            | NotificationEvent::Upgrade
            | NotificationEvent::Rename
            | NotificationEvent::Delete => {
                pos("media_item_id").map(|id| format!("marquee://media/{id}"))
            }
            _ => None,
        }
    }

    fn parse_event(raw: &str) -> NotificationEvent {
        match raw.trim().to_ascii_lowercase().as_str() {
            "grab" | "on_grab" => NotificationEvent::Grab,
            "import" | "on_import" => NotificationEvent::Import,
            "upgrade" | "on_upgrade" => NotificationEvent::Upgrade,
            "rename" | "on_rename" => NotificationEvent::Rename,
            "delete" | "on_delete" => NotificationEvent::Delete,
            "download_failed" | "on_download_failed" | "failed" => {
                NotificationEvent::DownloadFailed
            }
            "health_issue" | "on_health_issue" => NotificationEvent::HealthIssue,
            "request_pending" => NotificationEvent::RequestPending,
            "request_approved" => NotificationEvent::RequestApproved,
            "request_declined" => NotificationEvent::RequestDeclined,
            "request_available" => NotificationEvent::RequestAvailable,
            "issue_created" => NotificationEvent::IssueCreated,
            "issue_resolved" => NotificationEvent::IssueResolved,
            "test" => NotificationEvent::Test,
            _ => NotificationEvent::Import,
        }
    }
}

#[async_trait]
impl OutboxHandler for NotificationOutboxHandler {
    async fn dispatch(&self, topic: &str, payload: &Value) -> Result<(), anyhow::Error> {
        let cancel = CancellationToken::new();
        self.dispatch_with_cancel(topic, payload, &cancel).await
    }

    async fn dispatch_with_cancel(
        &self,
        topic: &str,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        if topic != OUTBOX_TOPIC_NOTIFICATION_DISPATCH {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(
                OutboxDispatchError::transient("Notification dispatch cancelled", None).into(),
            );
        }
        let event_str = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("import");
        let event = Self::parse_event(event_str);
        let title = payload
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Marquee: {}", event.as_str()));
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                let release = payload
                    .get("release_title")
                    .or_else(|| payload.get("source_title"))
                    .and_then(Value::as_str);
                let quality = payload.get("quality").and_then(Value::as_str);
                match (release, quality) {
                    (Some(r), Some(q)) => format!("{title} ({q}) — {r}"),
                    (Some(r), None) => format!("{title} — {r}"),
                    (None, Some(q)) => format!("{title} ({q})"),
                    (None, None) => format!("Event '{}' for {title}", event.as_str()),
                }
            });

        let mut notif = NotificationPayload::new(event, title, message, Some(payload.clone()));
        if let Some(deep_link) = Self::derive_deep_link(event, payload) {
            notif = notif.with_deep_link(Some(deep_link));
        }

        if let Some(cid) = payload.get("channel_id").and_then(Value::as_i64) {
            let row = notification_channels::Entity::find_by_id(cid)
                .one(self.service.db.read().conn())
                .await?;
            if let Some(row) = row
                && row.enabled
                && NotificationService::is_subscribed(&row, event)
                && self.service.channel_matches_event_tags(row.id, &notif).await?
            {
                let detailed = self
                    .service
                    .send_row_detailed(&row, &notif, Some(cancel))
                    .await;
                self.service
                    .persist_delivery_statuses(std::slice::from_ref(&detailed))
                    .await;
                if !detailed.outcome.ok {
                    let msg = format!(
                        "Notification delivery failed: {}: {}",
                        detailed.outcome.channel_name,
                        detailed.outcome.error.as_deref().unwrap_or("unknown error")
                    );
                    if detailed.permanent {
                        return Err(OutboxDispatchError::permanent(msg).into());
                    }
                    return Err(OutboxDispatchError::transient(msg, detailed.retry_after).into());
                }
            }
            return Ok(());
        }

        let detailed = self
            .service
            .dispatch_event_detailed(&notif, Some(cancel))
            .await?;
        let succeeded = detailed.iter().filter(|d| d.outcome.ok).count();
        let failed: Vec<&DetailedNotificationOutcome> =
            detailed.iter().filter(|d| !d.outcome.ok).collect();
        if failed.is_empty() {
            return Ok(());
        }

        let has_transient = failed.iter().any(|d| !d.permanent);
        let has_permanent = failed.iter().any(|d| d.permanent);
        if succeeded > 0 || (has_transient && has_permanent) {
            // Skip targeted retry enqueues if our lease was lost or shutdown cancelled us.
            if cancel.is_cancelled() {
                return Err(OutboxDispatchError::transient(
                    "Notification dispatch cancelled during partial fan-out",
                    None,
                )
                .into());
            }
            let transient_failed: Vec<(i64, u64)> = failed
                .iter()
                .filter(|d| !d.permanent)
                .map(|d| {
                    let delay_secs = d.retry_after.map(|ra| ra.as_secs().max(1)).unwrap_or(15);
                    (d.outcome.channel_id.as_i64(), delay_secs)
                })
                .collect();
            let permanent_failed: Vec<(i64, String)> = failed
                .iter()
                .filter(|d| d.permanent)
                .map(|d| {
                    (
                        d.outcome.channel_id.as_i64(),
                        marquee_integrations::http::redact_secrets_in_text(&format!(
                            "{}: {}",
                            d.outcome.channel_name,
                            d.outcome.error.as_deref().unwrap_or("delivery failed")
                        )),
                    )
                })
                .collect();
            if !transient_failed.is_empty() || !permanent_failed.is_empty() {
                let base_payload = payload.clone();
                let now = Utc::now().fixed_offset();
                self.service
                    .db
                    .write_tx_retry(|tx| {
                        let failed_targets = transient_failed.clone();
                        let perm_failed = permanent_failed.clone();
                        let base_payload = base_payload.clone();
                        Box::pin(async move {
                            for (cid, delay_secs) in failed_targets {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("channel_id".to_string(), Value::from(cid));
                                }
                                crate::outbox::OutboxDispatcher::enqueue_retry_in_tx(
                                    tx,
                                    crate::outbox::OutboxEventInput {
                                        topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                        dedup_key: None,
                                        payload: targeted,
                                    },
                                    delay_secs,
                                    1,
                                )
                                .await?;
                            }
                            for (cid, err_msg) in perm_failed {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("channel_id".to_string(), Value::from(cid));
                                }
                                let payload_json = serde_json::to_string(&targeted)
                                    .unwrap_or_else(|_| "{}".to_string());
                                marquee_db::entities::outbox_events::ActiveModel {
                                    topic: Set(OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string()),
                                    dedup_key: Set(None),
                                    payload_json: Set(payload_json),
                                    state: Set(marquee_domain::OutboxState::Dead
                                        .as_str()
                                        .to_string()),
                                    attempts: Set(1),
                                    next_attempt_at: Set(now),
                                    leased_until: Set(None),
                                    last_error: Set(Some(err_msg)),
                                    created_at: Set(now),
                                    ..Default::default()
                                }
                                .insert(tx)
                                .await?;
                            }
                            Ok::<(), CoreError>(())
                        })
                    })
                    .await?;
            }
            return Ok(());
        }

        let failures: Vec<String> = failed
            .iter()
            .map(|d| {
                format!(
                    "{}: {}",
                    d.outcome.channel_name,
                    d.outcome.error.as_deref().unwrap_or("unknown error")
                )
            })
            .collect();
        let msg = format!("Notification delivery failed: {}", failures.join("; "));
        if failed.iter().all(|d| d.permanent) {
            return Err(OutboxDispatchError::permanent(msg).into());
        }
        let max_retry_after = failed.iter().filter_map(|d| d.retry_after).max();
        Err(OutboxDispatchError::transient(msg, max_retry_after).into())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_db::entities::outbox_events;
    use marquee_domain::NotificationChannelType;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::notifications::{ChannelPublicConfig, ChannelSecretConfig};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::notifications::SaveNotificationChannelInput;
    use crate::outbox::OutboxHandler;

    #[tokio::test]
    async fn outbox_splits_mixed_permanent_and_transient_failures_when_none_succeed() {
        let srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/perm"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/trans"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "30"))
            .mount(&srv)
            .await;

        let pools = crate::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools.clone(), key, HttpClientFactory::new_default());

        svc.create(SaveNotificationChannelInput {
            name: "Perm Fail".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: false,
            on_import: true,
            on_upgrade: false,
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
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some(format!("{}/perm", srv.uri())),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig::default()),
        })
        .await
        .unwrap();
        svc.create(SaveNotificationChannelInput {
            name: "Trans Fail".to_string(),
            channel_type: NotificationChannelType::Webhook,
            enabled: true,
            allow_insecure_tls: false,
            on_grab: false,
            on_import: true,
            on_upgrade: false,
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
            tag_ids: vec![],
            config: ChannelPublicConfig {
                url: Some(format!("{}/trans", srv.uri())),
                ..Default::default()
            },
            secrets: Some(ChannelSecretConfig::default()),
        })
        .await
        .unwrap();

        let handler = NotificationOutboxHandler::new(svc);
        let res = handler
            .dispatch(
                OUTBOX_TOPIC_NOTIFICATION_DISPATCH,
                &serde_json::json!({ "event": "import", "title": "Dune" }),
            )
            .await;
        assert!(res.is_ok(), "mixed batch splits into targeted retry + dead row");

        let rows = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .all(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|r| r.state == "dead"));
        assert!(rows.iter().any(|r| r.state == "pending"));
    }
}
