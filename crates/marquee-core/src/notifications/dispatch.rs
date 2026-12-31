//! Notification event fan-out, tag-scoped matching, and batched delivery status persistence.
//!
//! Owns `dispatch_event`, `channel_matches_event_tags`, `persist_delivery_statuses`, and delivery
//! regression tests on `NotificationService`. Does *not* own channel CRUD or credential encryption
//! (`notifications::service`).
//! Invariants: all outbound HTTP/SMTP deliveries run outside DB write transactions with bounded
//! concurrency (`NOTIFICATION_FANOUT_CONCURRENCY`); statuses persist in one batched `write_tx`.

use std::collections::HashSet;

use chrono::Utc;
use futures::stream::{self, StreamExt};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    notification_channel_tags, notification_channels, version_target_tags, version_targets,
};
use marquee_domain::NotificationChannelId;
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::notifications::{NotificationEvent, NotificationPayload};

use super::service::{NOTIFICATION_FANOUT_CONCURRENCY, NotificationService};
use super::types::{
    DetailedNotificationOutcome, NotificationDispatchOutcome, classify_notification_error,
};
use crate::error::CoreError;

impl NotificationService {
    async fn load_event_target_tags(
        &self,
        payload: &NotificationPayload,
    ) -> Result<Option<HashSet<i64>>, CoreError> {
        let Some(data) = payload.details.as_ref() else {
            return Ok(None);
        };
        // Prefer snapshotted tag_ids embedded in delete payloads because `version_target_tags`
        // rows are already cascade-deleted when the outbox handler executes.
        if let Some(arr) = data.get("tag_ids").and_then(serde_json::Value::as_array) {
            return Ok(Some(
                arr.iter()
                    .filter_map(serde_json::Value::as_i64)
                    .collect::<HashSet<i64>>(),
            ));
        }
        let conn = self.db.read().conn();
        if let Some(vt_id) = data.get("version_target_id").and_then(serde_json::Value::as_i64) {
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(vt_id))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        if let Some(mid) = data.get("media_item_id").and_then(serde_json::Value::as_i64) {
            let vt_ids: Vec<i64> = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.eq(mid))
                .all(conn)
                .await?
                .into_iter()
                .map(|t| t.id)
                .collect();
            if vt_ids.is_empty() {
                return Ok(Some(HashSet::new()));
            }
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.is_in(vt_ids))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        Ok(None)
    }

    pub(super) async fn channel_matches_event_tags(
        &self,
        channel_id: i64,
        payload: &NotificationPayload,
    ) -> Result<bool, CoreError> {
        let event_tags = self.load_event_target_tags(payload).await?;
        let Some(target_tags) = event_tags else {
            return Ok(true);
        };
        let ch_tags = notification_channel_tags::Entity::find()
            .filter(notification_channel_tags::Column::ChannelId.eq(channel_id))
            .all(self.db.read().conn())
            .await?;
        if ch_tags.is_empty() {
            return Ok(true);
        }
        Ok(ch_tags.iter().any(|ct| target_tags.contains(&ct.tag_id)))
    }


    pub async fn dispatch_event(
        &self,
        payload: &NotificationPayload,
    ) -> Result<Vec<NotificationDispatchOutcome>, CoreError> {
        let detailed = self.dispatch_event_detailed(payload, None).await?;
        Ok(detailed.into_iter().map(|d| d.outcome).collect())
    }

    pub(super) async fn dispatch_event_detailed(
        &self,
        payload: &NotificationPayload,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<DetailedNotificationOutcome>, CoreError> {
        let rows = notification_channels::Entity::find()
            .filter(notification_channels::Column::Enabled.eq(true))
            .order_by_asc(notification_channels::Column::Id)
            .all(self.db.read().conn())
            .await?;

        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let tags_map = self.load_channel_tags_map(&ids).await?;
        let event_tags = self.load_event_target_tags(payload).await?;
        let target_rows: Vec<(usize, notification_channels::Model)> = rows
            .into_iter()
            .filter(|row| Self::is_subscribed(row, payload.event))
            .filter(|row| {
                let Some(ref target_tags) = event_tags else {
                    return true;
                };
                let Some(ch_tags) = tags_map.get(&row.id).filter(|t| !t.is_empty()) else {
                    return true;
                };
                ch_tags.iter().any(|t| target_tags.contains(&t.as_i64()))
            })
            .enumerate()
            .collect();

        if target_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Fan out outbound HTTP deliveries with bounded concurrency, then persist all statuses
        // in ONE single batched `write_tx` (avoiding N concurrent writers on SQLite).
        let svc = self.clone();
        let payload_owned = payload.clone();
        let cancel_owned = cancel.cloned();
        let mut indexed: Vec<(usize, DetailedNotificationOutcome)> =
            stream::iter(target_rows.into_iter().map(move |(idx, row)| {
                let svc = svc.clone();
                let payload_ref = payload_owned.clone();
                let cancel_opt = cancel_owned.clone();
                async move {
                    let res = svc
                        .send_row_detailed(&row, &payload_ref, cancel_opt.as_ref())
                        .await;
                    (idx, res)
                }
            }))
            .buffer_unordered(NOTIFICATION_FANOUT_CONCURRENCY)
            .collect()
            .await;

        indexed.sort_by_key(|(idx, _)| *idx);
        let detailed: Vec<DetailedNotificationOutcome> =
            indexed.into_iter().map(|(_, d)| d).collect();
        self.persist_delivery_statuses(&detailed).await;
        Ok(detailed)
    }

    pub(super) fn is_subscribed(
        row: &notification_channels::Model,
        event: NotificationEvent,
    ) -> bool {
        match event {
            NotificationEvent::Grab => row.on_grab,
            NotificationEvent::Import => row.on_import,
            NotificationEvent::Upgrade => row.on_upgrade,
            NotificationEvent::Rename => row.on_rename,
            NotificationEvent::Delete => row.on_delete,
            NotificationEvent::DownloadFailed => row.on_download_failed,
            NotificationEvent::HealthIssue => row.on_health_issue,
            NotificationEvent::RequestPending => row.on_request_pending,
            NotificationEvent::RequestApproved => row.on_request_approved,
            NotificationEvent::RequestDeclined => row.on_request_declined,
            NotificationEvent::RequestAvailable => row.on_request_available,
            NotificationEvent::IssueCreated => row.on_issue_created,
            NotificationEvent::IssueResolved => row.on_issue_resolved,
            NotificationEvent::Test => true,
        }
    }

    pub(super) async fn send_row_detailed(
        &self,
        row: &notification_channels::Model,
        payload: &NotificationPayload,
        cancel: Option<&CancellationToken>,
    ) -> DetailedNotificationOutcome {
        let channel_id = NotificationChannelId::new(row.id);
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id,
                    channel_name: row.name.clone(),
                    ok: false,
                    error: Some("Notification delivery cancelled".to_string()),
                },
                persist_status: false,
                permanent: false,
                retry_after: None,
            };
        }
        let channel = match self.build_channel(row).await {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                return DetailedNotificationOutcome {
                    outcome: NotificationDispatchOutcome {
                        channel_id,
                        channel_name: row.name.clone(),
                        ok: false,
                        error: Some(safe_err),
                    },
                    persist_status: true,
                    permanent: true,
                    retry_after: None,
                };
            }
        };

        let send_res = if let Some(tok) = cancel {
            tokio::select! {
                _ = tok.cancelled() => {
                    return DetailedNotificationOutcome {
                        outcome: NotificationDispatchOutcome {
                            channel_id,
                            channel_name: row.name.clone(),
                            ok: false,
                            error: Some("Notification delivery cancelled".to_string()),
                        },
                        persist_status: false,
                        permanent: false,
                        retry_after: None,
                    };
                }
                r = channel.send(payload) => r,
            }
        } else {
            channel.send(payload).await
        };

        match send_res {
            Ok(()) => DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id,
                    channel_name: row.name.clone(),
                    ok: true,
                    error: None,
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            Err(err) => {
                let (permanent, retry_after) = classify_notification_error(&err);
                let safe_err = redact_secrets_in_text(&err.to_string());
                DetailedNotificationOutcome {
                    outcome: NotificationDispatchOutcome {
                        channel_id,
                        channel_name: row.name.clone(),
                        ok: false,
                        error: Some(safe_err),
                    },
                    persist_status: true,
                    permanent,
                    retry_after,
                }
            }
        }
    }

    pub(super) async fn persist_delivery_statuses(&self, outcomes: &[DetailedNotificationOutcome]) {
        let updates: Vec<(i64, bool, Option<String>)> = outcomes
            .iter()
            .filter(|o| o.persist_status)
            .map(|o| {
                (
                    o.outcome.channel_id.as_i64(),
                    o.outcome.ok,
                    o.outcome.error.clone(),
                )
            })
            .collect();
        if updates.is_empty() {
            return;
        }
        let now = Utc::now().fixed_offset();
        if let Err(db_err) = self
            .db
            .write_tx(|tx| {
                let updates = updates.clone();
                Box::pin(async move {
                    for (cid, ok, err_msg) in updates {
                        if let Some(m) = notification_channels::Entity::find_by_id(cid)
                            .one(tx)
                            .await?
                        {
                            let mut am: notification_channels::ActiveModel = m.into();
                            if ok {
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_sent_at = Set(Some(now));
                            } else {
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(err_msg);
                            }
                            am.updated_at = Set(now);
                            am.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
        {
            tracing::warn!(
                count = outcomes.len(),
                error = %db_err,
                "Failed to persist batched notification delivery statuses"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use marquee_integrations::resilience::ClassifiedHttpError;

    use super::*;
    use super::super::service::*;
    use super::super::types::SaveNotificationChannelInput;
    use std::sync::Arc;
    use marquee_domain::NotificationChannelType;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_integrations::notifications::ChannelPublicConfig;

    #[tokio::test]
    async fn persist_delivery_statuses_batches_updates_in_single_tx_and_classifies_errors() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notif_batch.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools, key, HttpClientFactory::new_default());

        let c1 = svc
            .create(SaveNotificationChannelInput {
                name: "Webhook 1".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: true,
                on_delete: true,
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
                    url: Some("https://hooks.example.test/1".to_string()),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();
        let c2 = svc
            .create(SaveNotificationChannelInput {
                name: "Webhook 2".to_string(),
                channel_type: NotificationChannelType::Webhook,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: true,
                on_import: true,
                on_upgrade: true,
                on_rename: true,
                on_delete: true,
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
                    url: Some("https://hooks.example.test/2".to_string()),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();

        svc.persist_delivery_statuses(&[
            DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id: c1.id,
                    channel_name: c1.name.clone(),
                    ok: true,
                    error: None,
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id: c2.id,
                    channel_name: c2.name.clone(),
                    ok: false,
                    error: Some("HTTP 404 Not Found".to_string()),
                },
                persist_status: true,
                permanent: true,
                retry_after: None,
            },
        ])
        .await;

        let v1 = svc.get(c1.id).await.unwrap();
        let v2 = svc.get(c2.id).await.unwrap();
        assert_eq!(v1.last_status.as_deref(), Some("ok"));
        assert!(v1.last_sent_at.is_some());
        assert_eq!(v2.last_status.as_deref(), Some("error"));
        assert_eq!(v2.last_error.as_deref(), Some("HTTP 404 Not Found"));

        let perm: anyhow::Error = ClassifiedHttpError::permanent("HTTP 403").into();
        assert_eq!(classify_notification_error(&perm), (true, None));
        let trans: anyhow::Error =
            ClassifiedHttpError::transient("HTTP 429", Some(StdDuration::from_secs(12))).into();
        assert_eq!(
            classify_notification_error(&trans),
            (false, Some(StdDuration::from_secs(12)))
        );
    }

    #[tokio::test]
    async fn email_channel_crud_and_dedicated_request_event_subscriptions() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notif_email.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools.clone(), key, HttpClientFactory::new_default());

        // Missing recipients must fail validation.
        assert!(
            svc.create(SaveNotificationChannelInput {
                name: "Bad Email".to_string(),
                channel_type: NotificationChannelType::Email,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: false,
                on_upgrade: false,
                on_rename: false,
                on_delete: false,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: true,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: true,
                on_issue_created: false,
                on_issue_resolved: false,
                tag_ids: vec![],
                config: ChannelPublicConfig::default(),
                secrets: None,
            })
            .await
            .is_err()
        );

        let created = svc
            .create(SaveNotificationChannelInput {
                name: "Admin Email".to_string(),
                channel_type: NotificationChannelType::Email,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: false,
                on_upgrade: false,
                on_rename: false,
                on_delete: false,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: true,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: true,
                on_issue_created: false,
                on_issue_resolved: false,
                tag_ids: vec![],
                config: ChannelPublicConfig {
                    recipients: Some(vec![
                        "  Admin@Example.com ".to_string(),
                        "admin@example.com".to_string(),
                        "   ".to_string(),
                    ]),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();
        assert_eq!(created.channel_type, NotificationChannelType::Email);
        assert_eq!(
            created.config.recipients.as_deref(),
            Some(&["Admin@Example.com".to_string()][..])
        );
        assert!(matches!(
            svc.test_channel(created.id).await,
            Err(CoreError::Validation { .. })
        ));
        assert!(created.on_request_pending);
        assert!(!created.on_request_approved);
        assert!(created.on_request_available);

        let row = notification_channels::Entity::find_by_id(created.id.as_i64())
            .one(pools.read().conn())
            .await
            .unwrap()
            .unwrap();
        assert!(NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestPending
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestApproved
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestDeclined
        ));
        assert!(NotificationService::is_subscribed(
            &row,
            NotificationEvent::RequestAvailable
        ));
        assert!(!NotificationService::is_subscribed(
            &row,
            NotificationEvent::Import
        ));
    }

    #[tokio::test]
    async fn tag_scoped_channel_matches_delete_notification_via_snapshotted_tag_ids() {
        use marquee_db::entities::tags;
        use serde_json::json;

        let pools = crate::connect_migrate_and_bootstrap("sqlite::memory:")
            .await
            .unwrap();
        let now = Utc::now().fixed_offset();
        let (tag_x, tag_y) = pools
            .write_tx(|tx| {
                Box::pin(async move {
                    let tx_row = tags::ActiveModel {
                        name: Set("anime-tag".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let ty_row = tags::ActiveModel {
                        name: Set("other-tag".to_string()),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<(i64, i64), sea_orm::DbErr>((tx_row.id, ty_row.id))
                })
            })
            .await
            .unwrap();

        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = NotificationService::new(pools, key, HttpClientFactory::new_default());
        let ch = svc
            .create(SaveNotificationChannelInput {
                name: "Tag X Delete".to_string(),
                channel_type: NotificationChannelType::Email,
                enabled: true,
                allow_insecure_tls: false,
                on_grab: false,
                on_import: false,
                on_upgrade: false,
                on_rename: false,
                on_delete: true,
                on_download_failed: false,
                on_health_issue: false,
                on_request_pending: false,
                on_request_approved: false,
                on_request_declined: false,
                on_request_available: false,
                on_issue_created: false,
                on_issue_resolved: false,
                tag_ids: vec![marquee_domain::TagId::new(tag_x)],
                config: ChannelPublicConfig {
                    recipients: Some(vec!["ops@example.com".to_string()]),
                    ..Default::default()
                },
                secrets: None,
            })
            .await
            .unwrap();

        // Simulate post-cascade-delete payload referencing a deleted media_item_id with snapshotted tag_ids.
        let match_payload = NotificationPayload {
            event: NotificationEvent::Delete,
            title: "Deleted Show".to_string(),
            message: "Deleted".to_string(),
            details: Some(json!({
                "media_item_id": 999999,
                "version_target_id": 888888,
                "tag_ids": [tag_x],
            })),
            deep_link: None,
            timestamp: Utc::now(),
        };
        assert!(
            svc.channel_matches_event_tags(ch.id.as_i64(), &match_payload)
                .await
                .unwrap()
        );

        let mismatch_payload = NotificationPayload {
            event: NotificationEvent::Delete,
            title: "Deleted Other".to_string(),
            message: "Deleted".to_string(),
            details: Some(json!({
                "media_item_id": 999999,
                "version_target_id": 888888,
                "tag_ids": [tag_y],
            })),
            deep_link: None,
            timestamp: Utc::now(),
        };
        assert!(
            !svc.channel_matches_event_tags(ch.id.as_i64(), &mismatch_payload)
                .await
                .unwrap()
        );
    }
}
