//! Media server library refresh dispatch, outbox consumer, and batched status persistence.
//!
//! Owns `refresh_server`, `refresh_all`, `load_refresh_target_tags`, `persist_refresh_statuses`,
//! `MediaServerOutboxHandler`, and refresh/outbox unit tests. Does *not* own server CRUD or Plex
//! PIN discovery (`media_servers::mod`).
//! Invariants: outbound refresh HTTP calls execute outside DB write transactions with bounded
//! concurrency (`MEDIA_SERVER_FANOUT_CONCURRENCY`); status updates commit in one batched `write_tx`.

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::Utc;
use futures::stream::{self, StreamExt};
use marquee_db::entities::{media_servers, version_target_tags, version_targets};
use marquee_domain::MediaServerId;
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::media_servers::MediaServerEvent;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::types::{
    DetailedRefreshOutcome, MediaServerRefreshOutcome, classify_delivery_error,
};
use super::MediaServerService;
use crate::error::CoreError;
use crate::media_fs::OUTBOX_TOPIC_MEDIA_SERVER_REFRESH;
use crate::outbox::{OutboxDispatchError, OutboxHandler};

const MEDIA_SERVER_FANOUT_CONCURRENCY: usize = 4;

impl MediaServerService {
    async fn load_refresh_target_tags(
        &self,
        version_target_id: Option<i64>,
        media_item_id: Option<i64>,
    ) -> Result<Option<HashSet<i64>>, CoreError> {
        let conn = self.db.read().conn();
        if let Some(vt_id) = version_target_id {
            let rows = version_target_tags::Entity::find()
                .filter(version_target_tags::Column::VersionTargetId.eq(vt_id))
                .all(conn)
                .await?;
            return Ok(Some(rows.into_iter().map(|r| r.tag_id).collect()));
        }
        if let Some(mid) = media_item_id {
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


    pub async fn refresh_server(
        &self,
        id: MediaServerId,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<MediaServerRefreshOutcome, CoreError> {
        let row = media_servers::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Media server {id} not found")))?;
        let detailed = self.refresh_row_detailed(&row, path, event, None).await;
        self.persist_refresh_statuses(std::slice::from_ref(&detailed)).await;
        Ok(detailed.outcome)
    }

    pub async fn refresh_all(
        &self,
        path: Option<&str>,
        event: MediaServerEvent,
    ) -> Result<Vec<MediaServerRefreshOutcome>, CoreError> {
        let detailed = self.refresh_all_detailed(path, event, None, None).await?;
        Ok(detailed.into_iter().map(|d| d.outcome).collect())
    }

    async fn refresh_all_detailed(
        &self,
        path: Option<&str>,
        event: MediaServerEvent,
        target_tags: Option<HashSet<i64>>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<DetailedRefreshOutcome>, CoreError> {
        let rows = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .order_by_asc(media_servers::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        let tags_map = self.load_server_tags_map(&ids).await?;

        let target_rows: Vec<(usize, media_servers::Model)> = rows
            .into_iter()
            .filter(|row| path.is_none() || Self::is_subscribed(row, event))
            .filter(|row| {
                let Some(ref t_tags) = target_tags else {
                    return true;
                };
                let Some(srv_tags) = tags_map.get(&row.id).filter(|t| !t.is_empty()) else {
                    return true;
                };
                srv_tags.iter().any(|t| t_tags.contains(&t.as_i64()))
            })
            .enumerate()
            .collect();

        if target_rows.is_empty() {
            return Ok(Vec::new());
        }

        // Fan out outbound HTTP calls with bounded concurrency, then persist all statuses
        // in ONE single batched `write_tx` (avoiding N concurrent writers on SQLite).
        let path_owned = path.map(str::to_string);
        let svc = self.clone();
        let cancel_owned = cancel.cloned();
        let mut indexed_results: Vec<(usize, DetailedRefreshOutcome)> =
            stream::iter(target_rows.into_iter().map(move |(idx, row)| {
                let svc = svc.clone();
                let path_opt = path_owned.clone();
                let cancel_opt = cancel_owned.clone();
                async move {
                    let res = svc
                        .refresh_row_detailed(&row, path_opt.as_deref(), event, cancel_opt.as_ref())
                        .await;
                    (idx, res)
                }
            }))
            .buffer_unordered(MEDIA_SERVER_FANOUT_CONCURRENCY)
            .collect()
            .await;

        indexed_results.sort_by_key(|(idx, _)| *idx);
        let detailed: Vec<DetailedRefreshOutcome> =
            indexed_results.into_iter().map(|(_, res)| res).collect();
        self.persist_refresh_statuses(&detailed).await;
        Ok(detailed)
    }

    fn is_subscribed(row: &media_servers::Model, event: MediaServerEvent) -> bool {
        match event {
            MediaServerEvent::Import => row.notify_on_import,
            MediaServerEvent::Upgrade => row.notify_on_upgrade,
            MediaServerEvent::Rename => row.notify_on_rename,
            MediaServerEvent::Delete => row.notify_on_delete,
        }
    }

    async fn refresh_row_detailed(
        &self,
        row: &media_servers::Model,
        path: Option<&str>,
        event: MediaServerEvent,
        cancel: Option<&CancellationToken>,
    ) -> DetailedRefreshOutcome {
        let server_id = MediaServerId::new(row.id);
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: false,
                    message: "Media server refresh cancelled".to_string(),
                },
                persist_status: false,
                permanent: false,
                retry_after: None,
            };
        }
        let client_id = match self.instance_client_id().await {
            Ok(id) => id,
            Err(err) => {
                return DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: redact_secrets_in_text(&err.to_string()),
                    },
                    persist_status: false,
                    permanent: false,
                    retry_after: None,
                };
            }
        };
        let client = match self.build_client(row, client_id) {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                return DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: safe_err,
                    },
                    persist_status: false,
                    permanent: true,
                    retry_after: None,
                };
            }
        };

        let raw_path = path.map(str::trim).filter(|s| !s.is_empty());
        let req_fut = async {
            if let Some(p) = raw_path {
                client.refresh_path(p, event).await
            } else {
                client.refresh_all().await
            }
        };
        let res = if let Some(tok) = cancel {
            tokio::select! {
                _ = tok.cancelled() => {
                    return DetailedRefreshOutcome {
                        outcome: MediaServerRefreshOutcome {
                            server_id,
                            server_name: row.name.clone(),
                            ok: false,
                            message: "Media server refresh cancelled".to_string(),
                        },
                        persist_status: false,
                        permanent: false,
                        retry_after: None,
                    };
                }
                r = req_fut => r,
            }
        } else {
            req_fut.await
        };

        match res {
            Ok(msg) => DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id,
                    server_name: row.name.clone(),
                    ok: true,
                    message: redact_secrets_in_text(&msg),
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            Err(err) => {
                let (permanent, retry_after) = classify_delivery_error(&err);
                DetailedRefreshOutcome {
                    outcome: MediaServerRefreshOutcome {
                        server_id,
                        server_name: row.name.clone(),
                        ok: false,
                        message: redact_secrets_in_text(&err.to_string()),
                    },
                    persist_status: true,
                    permanent,
                    retry_after,
                }
            }
        }
    }

    async fn persist_refresh_statuses(&self, outcomes: &[DetailedRefreshOutcome]) {
        let updates: Vec<(i64, bool, String)> = outcomes
            .iter()
            .filter(|o| o.persist_status)
            .map(|o| (o.outcome.server_id.as_i64(), o.outcome.ok, o.outcome.message.clone()))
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
                    for (sid, ok, msg) in updates {
                        if let Some(m) = media_servers::Entity::find_by_id(sid).one(tx).await? {
                            let mut am: media_servers::ActiveModel = m.into();
                            if ok {
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_synced_at = Set(Some(now));
                            } else {
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(Some(msg));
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
                "Failed to persist batched media server refresh statuses"
            );
        }
    }

}

/// Outbox consumer for `OUTBOX_TOPIC_MEDIA_SERVER_REFRESH`.
pub struct MediaServerOutboxHandler {
    service: MediaServerService,
}

impl MediaServerOutboxHandler {
    pub fn new(service: MediaServerService) -> Self {
        Self { service }
    }
}

#[async_trait]
impl OutboxHandler for MediaServerOutboxHandler {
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
        if topic != OUTBOX_TOPIC_MEDIA_SERVER_REFRESH {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Media server refresh cancelled", None).into());
        }
        let path = payload.get("path").and_then(Value::as_str);
        let event = match payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("import")
        {
            "upgrade" | "on_upgrade" => MediaServerEvent::Upgrade,
            "rename" | "on_rename" => MediaServerEvent::Rename,
            "delete" | "on_delete" => MediaServerEvent::Delete,
            _ => MediaServerEvent::Import,
        };
        let target_server_id = payload
            .get("server_id")
            .and_then(Value::as_i64)
            .map(MediaServerId::new);

        if let Some(sid) = target_server_id {
            let row = media_servers::Entity::find_by_id(sid.as_i64())
                .one(self.service.db.read().conn())
                .await?;
            let Some(row) = row else {
                return Ok(());
            };
            if !row.enabled || (path.is_some() && !MediaServerService::is_subscribed(&row, event)) {
                return Ok(());
            }
            let target_tags = if let Some(arr) = payload.get("tag_ids").and_then(Value::as_array) {
                Some(
                    arr.iter()
                        .filter_map(Value::as_i64)
                        .collect::<HashSet<i64>>(),
                )
            } else {
                self.service
                    .load_refresh_target_tags(
                        payload.get("version_target_id").and_then(Value::as_i64),
                        payload.get("media_item_id").and_then(Value::as_i64),
                    )
                    .await?
            };
            if let Some(ref t_tags) = target_tags {
                let tags_map = self.service.load_server_tags_map(&[row.id]).await?;
                if let Some(srv_tags) = tags_map.get(&row.id).filter(|t| !t.is_empty())
                    && !srv_tags.iter().any(|t| t_tags.contains(&t.as_i64()))
                {
                    return Ok(());
                }
            }
            let detailed = self
                .service
                .refresh_row_detailed(&row, path, event, Some(cancel))
                .await;
            self.service
                .persist_refresh_statuses(std::slice::from_ref(&detailed))
                .await;
            if !detailed.outcome.ok {
                let msg = format!(
                    "Media server refresh failed: {}: {}",
                    detailed.outcome.server_name, detailed.outcome.message
                );
                if detailed.permanent {
                    return Err(OutboxDispatchError::permanent(msg).into());
                }
                return Err(OutboxDispatchError::transient(msg, detailed.retry_after).into());
            }
            return Ok(());
        }

        // Prefer snapshotted tag_ids embedded in delete outbox payloads because the
        // `version_target_tags` rows are already cascade-deleted when the outbox runs.
        let target_tags = if let Some(arr) = payload.get("tag_ids").and_then(Value::as_array) {
            Some(
                arr.iter()
                    .filter_map(Value::as_i64)
                    .collect::<HashSet<i64>>(),
            )
        } else {
            self.service
                .load_refresh_target_tags(
                    payload.get("version_target_id").and_then(Value::as_i64),
                    payload.get("media_item_id").and_then(Value::as_i64),
                )
                .await?
        };
        let detailed = self
            .service
            .refresh_all_detailed(path, event, target_tags, Some(cancel))
            .await?;
        let succeeded = detailed.iter().filter(|d| d.outcome.ok).count();
        let failed: Vec<&DetailedRefreshOutcome> =
            detailed.iter().filter(|d| !d.outcome.ok).collect();
        if failed.is_empty() {
            return Ok(());
        }

        // On partial or mixed permanent+transient failure, enqueue targeted per-server retries
        // for transiently failed servers and record dead-letter rows for permanently failed servers
        // so nothing is dropped or retried needlessly.
        let has_transient = failed.iter().any(|d| !d.permanent);
        let has_permanent = failed.iter().any(|d| d.permanent);
        if succeeded > 0 || (has_transient && has_permanent) {
            // Skip targeted retry enqueues if our lease was lost or shutdown cancelled us.
            if cancel.is_cancelled() {
                return Err(OutboxDispatchError::transient(
                    "Media server refresh cancelled during partial fan-out",
                    None,
                )
                .into());
            }
            let transient_failed: Vec<(i64, u64)> = failed
                .iter()
                .filter(|d| !d.permanent)
                .map(|d| {
                    let delay_secs = d.retry_after.map(|ra| ra.as_secs().max(1)).unwrap_or(15);
                    (d.outcome.server_id.as_i64(), delay_secs)
                })
                .collect();
            let permanent_failed: Vec<(i64, String)> = failed
                .iter()
                .filter(|d| d.permanent)
                .map(|d| {
                    (
                        d.outcome.server_id.as_i64(),
                        redact_secrets_in_text(&format!(
                            "{}: {}",
                            d.outcome.server_name, d.outcome.message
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
                            for (sid, delay_secs) in failed_targets {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("server_id".to_string(), Value::from(sid));
                                }
                                crate::outbox::OutboxDispatcher::enqueue_retry_in_tx(
                                    tx,
                                    crate::outbox::OutboxEventInput {
                                        topic: OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string(),
                                        dedup_key: None,
                                        payload: targeted,
                                    },
                                    delay_secs,
                                    1,
                                )
                                .await?;
                            }
                            for (sid, err_msg) in perm_failed {
                                let mut targeted = base_payload.clone();
                                if let Some(obj) = targeted.as_object_mut() {
                                    obj.insert("server_id".to_string(), Value::from(sid));
                                }
                                let payload_json = serde_json::to_string(&targeted)
                                    .unwrap_or_else(|_| "{}".to_string());
                                marquee_db::entities::outbox_events::ActiveModel {
                                    topic: Set(OUTBOX_TOPIC_MEDIA_SERVER_REFRESH.to_string()),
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
            .map(|d| format!("{}: {}", d.outcome.server_name, d.outcome.message))
            .collect();
        let msg = format!("Media server refresh failed: {}", failures.join("; "));
        let all_permanent = failed.iter().all(|d| d.permanent);
        if all_permanent {
            return Err(OutboxDispatchError::permanent(msg).into());
        }
        let max_retry_after = failed.iter().filter_map(|d| d.retry_after).max();
        Err(OutboxDispatchError::transient(msg, max_retry_after).into())
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use super::super::*;
    use super::super::types::validate_path_mappings;
    use std::sync::Arc;
    use std::time::Duration as StdDuration;
    use marquee_integrations::resilience::ClassifiedHttpError;
    use marquee_integrations::http::HttpClientFactory;
    use marquee_domain::MediaServerType;
    use marquee_integrations::media_servers::PathMapping;

    #[test]
    fn validate_path_mappings_rejects_control_chars_and_traversal() {
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data/movies".to_string(),
            remote_prefix: "/media/movies".to_string(),
        }])
        .is_ok());
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data/../etc".to_string(),
            remote_prefix: "/media".to_string(),
        }])
        .is_err());
        assert!(validate_path_mappings(&[PathMapping {
            local_prefix: "/data\nmovies".to_string(),
            remote_prefix: "/media".to_string(),
        }])
        .is_err());
    }

    #[tokio::test]
    async fn persist_refresh_statuses_batches_updates_in_single_tx_and_classifies_errors() {
        use tempfile::TempDir;

        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("ms_batch.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let svc = MediaServerService::new(pools.clone(), key, HttpClientFactory::new_default());

        let s1 = svc
            .create(
                SaveMediaServerInput {
                    name: "Plex 1".to_string(),
                    server_type: MediaServerType::Plex,
                    base_url: "http://plex1.local:32400".to_string(),
                    api_token: Some(secrecy::SecretString::from("tok1".to_string())),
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
            .unwrap();
        let s2 = svc
            .create(
                SaveMediaServerInput {
                    name: "Jellyfin 2".to_string(),
                    server_type: MediaServerType::Jellyfin,
                    base_url: "http://jf2.local:8096".to_string(),
                    api_token: Some(secrecy::SecretString::from("tok2".to_string())),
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
            .unwrap();

        svc.persist_refresh_statuses(&[
            DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id: s1.id,
                    server_name: s1.name.clone(),
                    ok: true,
                    message: "ok".to_string(),
                },
                persist_status: true,
                permanent: false,
                retry_after: None,
            },
            DetailedRefreshOutcome {
                outcome: MediaServerRefreshOutcome {
                    server_id: s2.id,
                    server_name: s2.name.clone(),
                    ok: false,
                    message: "HTTP 401 Unauthorized".to_string(),
                },
                persist_status: true,
                permanent: true,
                retry_after: None,
            },
        ])
        .await;

        let v1 = svc.get(s1.id).await.unwrap();
        let v2 = svc.get(s2.id).await.unwrap();
        assert_eq!(v1.last_status.as_deref(), Some("ok"));
        assert!(v1.last_error.is_none());
        assert_eq!(v2.last_status.as_deref(), Some("error"));
        assert_eq!(v2.last_error.as_deref(), Some("HTTP 401 Unauthorized"));

        let perm_err: anyhow::Error = ClassifiedHttpError::permanent("HTTP 401").into();
        assert_eq!(classify_delivery_error(&perm_err), (true, None));
        let trans_err: anyhow::Error =
            ClassifiedHttpError::transient("HTTP 429", Some(StdDuration::from_secs(45))).into();
        assert_eq!(
            classify_delivery_error(&trans_err),
            (false, Some(StdDuration::from_secs(45)))
        );
    }
}
