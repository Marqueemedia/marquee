//! Transactional outbox consumer for `OUTBOX_TOPIC_MOBILE_PUSH` (`mobile.push_send`).
//!
//! Owns [`MobilePushOutboxHandler`], dispatching RFC 8291 end-to-end encrypted alerts via
//! [`UnifiedPushClient`] / [`PushRelayClient`] and strictly sanitized numeric APNs Live Activity
//! updates. Does *not* own device/preference CRUD (`devices.rs`, `preferences.rs`).
//! Invariants: never holds DB write transactions across HTTP calls; re-verifies live `!disabled`
//! and RBAC category permissions at delivery time; skips quiet-hours alerts cleanly without
//! removing inbox rows; auto-deletes devices/activities on CAS-matched `Unregistered` (`410` on
//! relay, `404`/`410` on UnifiedPush).

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use secrecy::ExposeSecret;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use marquee_db::entities::{
    user_live_activities, user_notifications, user_push_devices, user_push_preferences,
};
use marquee_domain::UserId;
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::mobile_push::{
    ApnsAlertRelayRequest, ApnsEnvironment, ApnsLiveActivityEvent, ApnsLiveActivityRelayRequest,
    FcmDataRelayRequest, LiveActivityContentState, LiveActivityStage, MAX_PUSH_PLAINTEXT_BYTES,
    MobilePushError, PushDeliveryOutcome, PushEnvelope, PushPriority, PushRelayClient,
    RelaySendPayload, UnifiedPushClient, encrypt_web_push,
};

use crate::error::CoreError;
use crate::outbox::{OUTBOX_TOPIC_MOBILE_PUSH, OutboxDispatchError, OutboxHandler};

use super::dispatch::resolve_live_user_permissions_conn;
use super::preferences::{is_in_quiet_hours, prefs_model_to_view};
use super::{
    MAX_DEVICE_LAST_ERROR_CHARS, MobileNotificationMetadata, MobilePushService,
    aad_mobile_live_activity, aad_mobile_push_device, category_required_permission,
    truncate_utf8_chars,
};

const DEFAULT_PUSH_TTL_SECS: u32 = 86_400;

/// Outbox handler for `OUTBOX_TOPIC_MOBILE_PUSH`.
pub struct MobilePushOutboxHandler {
    service: MobilePushService,
}

impl MobilePushOutboxHandler {
    pub fn new(service: MobilePushService) -> Self {
        Self { service }
    }

    fn build_envelope(notif: &user_notifications::Model) -> Result<Vec<u8>, MobilePushError> {
        let meta: MobileNotificationMetadata = notif
            .metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let mut envelope = PushEnvelope {
            v: 1,
            id: notif.id,
            category: notif.category.clone(),
            title: notif.title.clone(),
            body: notif.body.clone(),
            deep_link: notif.deep_link.clone(),
            media_item_id: meta.media_item_id,
            request_id: meta.request_id,
            issue_id: meta.issue_id,
            version_target_id: meta.version_target_id,
            artwork_path: meta.artwork_path,
            actions: meta.actions,
            stage: meta.stage,
            progress_pct: meta.progress_pct,
            eta_secs: meta.eta_secs,
        };
        let mut bytes = serde_json::to_vec(&envelope)
            .map_err(|e| MobilePushError::Validation(format!("Envelope serialize error: {e}")))?;
        if bytes.len() > MAX_PUSH_PLAINTEXT_BYTES {
            // Trim body safely on UTF-8 char boundaries until JSON fits within RFC 8291 ceiling.
            let mut max_chars = envelope.body.chars().count().min(200);
            while bytes.len() > MAX_PUSH_PLAINTEXT_BYTES && max_chars > 0 {
                max_chars = max_chars.saturating_sub(24);
                envelope.body = truncate_utf8_chars(&notif.body, max_chars);
                bytes = serde_json::to_vec(&envelope).map_err(|e| {
                    MobilePushError::Validation(format!("Envelope serialize error: {e}"))
                })?;
            }
            if bytes.len() > MAX_PUSH_PLAINTEXT_BYTES {
                envelope.title = truncate_utf8_chars(&notif.title, 80);
                envelope.body.clear();
                bytes = serde_json::to_vec(&envelope).map_err(|e| {
                    MobilePushError::Validation(format!("Envelope serialize error: {e}"))
                })?;
            }
        }
        Ok(bytes)
    }

    fn parse_stage(raw: &str) -> Option<LiveActivityStage> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(LiveActivityStage::Queued),
            "downloading" => Some(LiveActivityStage::Downloading),
            "importing" => Some(LiveActivityStage::Importing),
            "available" => Some(LiveActivityStage::Available),
            "failed" => Some(LiveActivityStage::Failed),
            _ => None,
        }
    }

    async fn record_device_success(&self, device_id: i64) {
        let now = Utc::now().fixed_offset();
        let _ = self
            .service
            .inner
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    if let Some(row) = user_push_devices::Entity::find_by_id(device_id)
                        .one(tx)
                        .await?
                    {
                        let mut am: user_push_devices::ActiveModel = row.into();
                        am.last_delivered_at = Set(Some(now));
                        am.last_error = Set(None);
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    async fn record_device_error(
        &self,
        device_id: i64,
        expected_ep_enc: Option<&str>,
        err_msg: &str,
    ) {
        let clean = truncate_utf8_chars(
            &redact_secrets_in_text(err_msg),
            MAX_DEVICE_LAST_ERROR_CHARS,
        );
        let expected_ep_enc = expected_ep_enc.map(str::to_string);
        let now = Utc::now().fixed_offset();
        let _ = self
            .service
            .inner
            .db
            .write_tx_retry(|tx| {
                let clean = clean.clone();
                let expected_ep_enc = expected_ep_enc.clone();
                Box::pin(async move {
                    if let Some(row) = user_push_devices::Entity::find_by_id(device_id)
                        .one(tx)
                        .await?
                    {
                        if let Some(expected) = expected_ep_enc.as_deref()
                            && row.endpoint_or_token_enc.as_deref() != Some(expected)
                        {
                            // Token rotated concurrently while this request was in flight.
                            return Ok::<(), CoreError>(());
                        }
                        let mut am: user_push_devices::ActiveModel = row.into();
                        am.last_error = Set(Some(clean));
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    async fn delete_device(&self, device_id: i64, expected_ep_enc: &str) {
        let expected_ep_enc = expected_ep_enc.to_string();
        let _ = self
            .service
            .inner
            .db
            .write_tx_retry(|tx| {
                let expected_ep_enc = expected_ep_enc.clone();
                Box::pin(async move {
                    user_push_devices::Entity::delete_many()
                        .filter(user_push_devices::Column::Id.eq(device_id))
                        .filter(user_push_devices::Column::EndpointOrTokenEnc.eq(expected_ep_enc))
                        .exec(tx)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    async fn delete_live_activity(&self, activity_id: i64, expected_token_enc: Option<&str>) {
        let expected_token_enc = expected_token_enc.map(str::to_string);
        let _ = self
            .service
            .inner
            .db
            .write_tx_retry(|tx| {
                let expected_token_enc = expected_token_enc.clone();
                Box::pin(async move {
                    let mut q = user_live_activities::Entity::delete_many()
                        .filter(user_live_activities::Column::Id.eq(activity_id));
                    if let Some(expected) = expected_token_enc {
                        q = q.filter(user_live_activities::Column::PushTokenEnc.eq(expected));
                    }
                    q.exec(tx).await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }

    fn map_push_err(err: MobilePushError) -> anyhow::Error {
        let msg = redact_secrets_in_text(&err.to_string());
        match err {
            MobilePushError::Http(ref http) if !http.permanent => {
                OutboxDispatchError::transient(msg, http.retry_after).into()
            }
            _ => OutboxDispatchError::permanent(msg).into(),
        }
    }

    async fn dispatch_notification(
        &self,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        let Some(notification_id) = payload.get("notification_id").and_then(Value::as_i64) else {
            return Ok(());
        };
        let Some(device_id) = payload.get("device_id").and_then(Value::as_i64) else {
            return Ok(());
        };
        let conn = self.service.inner.db.read().conn();

        let Some(notif) = user_notifications::Entity::find_by_id(notification_id)
            .one(conn)
            .await?
        else {
            return Ok(());
        };
        let Some(device) = user_push_devices::Entity::find_by_id(device_id)
            .one(conn)
            .await?
        else {
            return Ok(());
        };
        if device.user_id != notif.user_id || device.transport == "direct_poll" {
            return Ok(());
        }
        let Ok(user_id) = device.user_id.parse::<UserId>() else {
            return Ok(());
        };

        // Re-check live user enabled status and RBAC permission strictly at delivery time.
        let Some(perms) = resolve_live_user_permissions_conn(conn, user_id).await? else {
            return Ok(());
        };
        if let Some(req_perm) = category_required_permission(&notif.category)
            && !perms.contains(req_perm)
        {
            return Ok(());
        }

        // Honor live user preferences & quiet hours for non-test notifications.
        if notif.category != "test"
            && let Some(pref_row) = user_push_preferences::Entity::find_by_id(&device.user_id)
                .one(conn)
                .await?
        {
            let prefs = prefs_model_to_view(pref_row);
            if !prefs.enabled
                || !prefs.categories.get(&notif.category).copied().unwrap_or(true)
                || is_in_quiet_hours(&prefs, Utc::now())
            {
                return Ok(());
            }
        }

        let mobile_cfg = self.service.inner.settings.get_mobile().await?;
        if device.transport == "relay" {
            let relay_missing = self.service.inner.settings.push_relay_url().is_none();
            if relay_missing || !mobile_cfg.push_relay_enabled {
                if notif.category != "test" {
                    return Ok(());
                }
                let msg = if relay_missing {
                    "Push relay is not configured"
                } else {
                    "Push relay is disabled in settings"
                };
                self.record_device_error(device.id, device.endpoint_or_token_enc.as_deref(), msg)
                    .await;
                return Err(OutboxDispatchError::permanent(msg).into());
            }
        }

        let aad = aad_mobile_push_device(device.id);
        let Some(ep_enc) = device.endpoint_or_token_enc.as_deref() else {
            return Ok(());
        };
        let Some(p256dh) = device.e2e_p256dh_b64.as_deref() else {
            return Ok(());
        };
        let Some(auth_enc) = device.e2e_auth_secret_enc.as_deref() else {
            return Ok(());
        };
        let endpoint_or_token = match self.service.inner.secret_key.decrypt_with_aad(ep_enc, &aad) {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("Decrypt device endpoint failed: {e}");
                self.record_device_error(device.id, Some(ep_enc), &msg)
                    .await;
                return Err(OutboxDispatchError::permanent(msg).into());
            }
        };
        let auth_secret = match self
            .service
            .inner
            .secret_key
            .decrypt_with_aad(auth_enc, &aad)
        {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("Decrypt device auth failed: {e}");
                self.record_device_error(device.id, Some(ep_enc), &msg)
                    .await;
                return Err(OutboxDispatchError::permanent(msg).into());
            }
        };

        let plaintext = Self::build_envelope(&notif).map_err(Self::map_push_err)?;
        let ciphertext =
            encrypt_web_push(p256dh, auth_secret.expose_secret(), &plaintext)
                .map_err(Self::map_push_err)?;

        let high_priority = matches!(
            notif.category.as_str(),
            "request_pending" | "issue_created" | "download_failed" | "health_issue" | "test"
        );

        let send_fut = async {
            match device.transport.as_str() {
                "unified_push" => {
                    let client = UnifiedPushClient::new(
                        self.service.inner.http.clone(),
                        self.service.inner.http_resilience.clone(),
                    );
                    client
                        .send_encrypted(
                            endpoint_or_token.expose_secret(),
                            &mobile_cfg.unified_push_allowed_origins,
                            &ciphertext,
                            DEFAULT_PUSH_TTL_SECS,
                            high_priority,
                        )
                        .await
                }
                "relay" => {
                    let Some(relay_url) = self.service.inner.settings.push_relay_url() else {
                        return Ok(PushDeliveryOutcome::Delivered);
                    };
                    let instance_id = self
                        .service
                        .inner
                        .config_store
                        .get_instance_id()
                        .await
                        .map_err(|e| MobilePushError::Validation(e.to_string()))?;
                    let client = PushRelayClient::new(
                        self.service.inner.http.clone(),
                        self.service.inner.http_resilience.clone(),
                        relay_url,
                        self.service.inner.settings.push_relay_token(),
                        instance_id,
                    );
                    let payload_b64 = URL_SAFE_NO_PAD.encode(&ciphertext);
                    let priority = if high_priority {
                        PushPriority::High
                    } else {
                        PushPriority::Normal
                    };
                    let relay_payload = match device.push_provider.as_str() {
                        "apns" => RelaySendPayload::Apns(ApnsAlertRelayRequest {
                            environment: if device.apns_environment == "sandbox" {
                                ApnsEnvironment::Sandbox
                            } else {
                                ApnsEnvironment::Production
                            },
                            device_token: endpoint_or_token.expose_secret().to_string(),
                            encoding: "aes128gcm",
                            payload_b64,
                            ttl_secs: Some(DEFAULT_PUSH_TTL_SECS),
                            priority: Some(priority),
                            collapse_id: Some(format!("mq-{}", notif.id)),
                            thread_id: Some(notif.category.clone()),
                        }),
                        "fcm" => RelaySendPayload::Fcm(FcmDataRelayRequest {
                            device_token: endpoint_or_token.expose_secret().to_string(),
                            encoding: "aes128gcm",
                            payload_b64,
                            ttl_secs: Some(DEFAULT_PUSH_TTL_SECS),
                            priority: Some(priority),
                            collapse_key: Some(format!("mq-{}", notif.category)),
                        }),
                        other => {
                            return Err(MobilePushError::Validation(format!(
                                "Unsupported relay provider '{other}'"
                            )));
                        }
                    };
                    client.send(&relay_payload).await
                }
                _ => Ok(PushDeliveryOutcome::Delivered),
            }
        };

        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(OutboxDispatchError::transient("Mobile push cancelled", None).into());
            }
            res = send_fut => res,
        };

        match outcome {
            Ok(PushDeliveryOutcome::Delivered) => {
                self.record_device_success(device.id).await;
                Ok(())
            }
            Ok(PushDeliveryOutcome::Unregistered { reason }) => {
                tracing::info!(
                    device_id = device.id,
                    transport = %device.transport,
                    reason = %reason,
                    "Deleting unregistered mobile push device"
                );
                self.delete_device(device.id, ep_enc).await;
                Ok(())
            }
            Err(err) => {
                // Skip persisting transient cancellation errors.
                self.record_device_error(device.id, Some(ep_enc), &err.to_string())
                    .await;
                Err(Self::map_push_err(err))
            }
        }
    }

    async fn dispatch_live_activity(
        &self,
        payload: &Value,
        cancel: &CancellationToken,
    ) -> Result<(), anyhow::Error> {
        let Some(activity_id) = payload.get("activity_id").and_then(Value::as_i64) else {
            return Ok(());
        };
        let Some(stage) = payload
            .get("stage")
            .and_then(Value::as_str)
            .and_then(Self::parse_stage)
        else {
            return Ok(());
        };
        let progress_pct = payload
            .get("progress_pct")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(100) as u8;
        let eta_secs = payload
            .get("eta_secs")
            .and_then(Value::as_u64)
            .map(|e| e.min(86_400) as u32);

        let conn = self.service.inner.db.read().conn();
        let Some(activity) = user_live_activities::Entity::find_by_id(activity_id)
            .one(conn)
            .await?
        else {
            return Ok(());
        };
        if activity.expires_at.with_timezone(&Utc) <= Utc::now() {
            self.delete_live_activity(activity_id, Some(&activity.push_token_enc))
                .await;
            return Ok(());
        }
        let Some(device) = user_push_devices::Entity::find_by_id(activity.device_id)
            .one(conn)
            .await?
        else {
            self.delete_live_activity(activity_id, None).await;
            return Ok(());
        };
        if device.platform != "ios"
            || device.transport != "relay"
            || device.push_provider != "apns"
        {
            return Ok(());
        }
        let Ok(user_id) = activity.user_id.parse::<UserId>() else {
            return Ok(());
        };
        let Some(perms) = resolve_live_user_permissions_conn(conn, user_id).await? else {
            return Ok(());
        };
        if !perms.contains("library.view") {
            return Ok(());
        }

        let mobile_cfg = self.service.inner.settings.get_mobile().await?;
        let Some(relay_url) = self.service.inner.settings.push_relay_url() else {
            return Ok(());
        };
        if !mobile_cfg.push_relay_enabled {
            return Ok(());
        }

        let aad = aad_mobile_live_activity(activity.id);
        let token = self
            .service
            .inner
            .secret_key
            .decrypt_with_aad(&activity.push_token_enc, &aad)
            .map_err(|e| {
                OutboxDispatchError::permanent(format!("Decrypt Live Activity token failed: {e}"))
            })?;
        let instance_id = self
            .service
            .inner
            .config_store
            .get_instance_id()
            .await
            .map_err(|e| OutboxDispatchError::permanent(e.to_string()))?;

        let now_ts = Utc::now().timestamp();
        let is_end = stage.is_terminal();
        let relay_payload = RelaySendPayload::ApnsLiveActivity(ApnsLiveActivityRelayRequest {
            environment: if device.apns_environment == "sandbox" {
                ApnsEnvironment::Sandbox
            } else {
                ApnsEnvironment::Production
            },
            device_token: token.expose_secret().to_string(),
            event: if is_end {
                ApnsLiveActivityEvent::End
            } else {
                ApnsLiveActivityEvent::Update
            },
            timestamp: now_ts,
            dismissal_date: is_end.then_some(now_ts + 300),
            priority: Some(if is_end {
                PushPriority::High
            } else {
                PushPriority::Normal
            }),
            content_state: LiveActivityContentState {
                stage,
                progress_pct,
                eta_secs: if is_end { None } else { eta_secs },
            },
        });

        let client = PushRelayClient::new(
            self.service.inner.http.clone(),
            self.service.inner.http_resilience.clone(),
            relay_url,
            self.service.inner.settings.push_relay_token(),
            instance_id,
        );

        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(OutboxDispatchError::transient("Live Activity push cancelled", None).into());
            }
            res = client.send(&relay_payload) => res,
        };

        match outcome {
            Ok(PushDeliveryOutcome::Delivered) => {
                self.record_device_success(device.id).await;
                if is_end {
                    self.delete_live_activity(activity_id, Some(&activity.push_token_enc))
                        .await;
                }
                Ok(())
            }
            Ok(PushDeliveryOutcome::Unregistered { reason }) => {
                tracing::info!(
                    activity_id = activity_id,
                    reason = %reason,
                    "Deleting unregistered iOS Live Activity"
                );
                self.delete_live_activity(activity_id, Some(&activity.push_token_enc))
                    .await;
                Ok(())
            }
            Err(err) => Err(Self::map_push_err(err)),
        }
    }
}

#[async_trait]
impl OutboxHandler for MobilePushOutboxHandler {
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
        if topic != OUTBOX_TOPIC_MOBILE_PUSH {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Mobile push cancelled", None).into());
        }
        match payload.get("kind").and_then(Value::as_str) {
            Some("notification") => self.dispatch_notification(payload, cancel).await,
            Some("live_activity") => self.dispatch_live_activity(payload, cancel).await,
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_notif(metadata_json: Option<String>) -> user_notifications::Model {
        user_notifications::Model {
            id: 9042,
            user_id: "user-1".to_string(),
            category: "request_pending".to_string(),
            title: "New Request".to_string(),
            body: "Dune: Part Two".to_string(),
            deep_link: Some("marquee://request/42".to_string()),
            metadata_json,
            read_at: None,
            created_at: Utc::now().fixed_offset(),
        }
    }

    #[test]
    fn build_envelope_emits_integer_ids_and_optional_progress_fields() {
        let notif = sample_notif(Some(
            serde_json::json!({
                "media_item_id": 412,
                "request_id": 42,
                "issue_id": 7,
                "version_target_id": 81,
                "artwork_path": "/api/v1/artwork/media/412/poster?size=250",
                "actions": ["approve", "decline"],
                "stage": "downloading",
                "progress_pct": 68,
                "eta_secs": 140
            })
            .to_string(),
        ));
        let bytes = MobilePushOutboxHandler::build_envelope(&notif).expect("build envelope");
        let val: Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert_eq!(val["v"], serde_json::json!(1));
        assert!(val["id"].is_i64(), "id must be JSON integer: {val}");
        assert_eq!(val["id"], serde_json::json!(9042));
        assert_eq!(val["media_item_id"], serde_json::json!(412));
        assert_eq!(val["request_id"], serde_json::json!(42));
        assert_eq!(val["issue_id"], serde_json::json!(7));
        assert_eq!(val["version_target_id"], serde_json::json!(81));
        assert_eq!(val["stage"], serde_json::json!("downloading"));
        assert_eq!(val["progress_pct"], serde_json::json!(68));
        assert_eq!(val["eta_secs"], serde_json::json!(140));

        // Omitting progress fields excludes them from the serialized envelope.
        let minimal = sample_notif(None);
        let min_bytes =
            MobilePushOutboxHandler::build_envelope(&minimal).expect("minimal envelope");
        let min_val: Value = serde_json::from_slice(&min_bytes).expect("valid JSON");
        assert_eq!(min_val["id"], serde_json::json!(9042));
        assert!(min_val.get("stage").is_none());
        assert!(min_val.get("progress_pct").is_none());
        assert!(min_val.get("eta_secs").is_none());
        assert!(min_val.get("actions").is_none());
    }

    #[test]
    fn build_envelope_parses_legacy_string_metadata_ids_as_integers() {
        let notif = sample_notif(Some(
            serde_json::json!({
                "media_item_id": "412",
                "request_id": "42",
                "issue_id": "9",
                "version_target_id": "81"
            })
            .to_string(),
        ));
        let bytes = MobilePushOutboxHandler::build_envelope(&notif).expect("legacy envelope");
        let val: Value = serde_json::from_slice(&bytes).expect("valid JSON");
        assert!(val["id"].is_i64());
        assert_eq!(val["media_item_id"], serde_json::json!(412));
        assert_eq!(val["request_id"], serde_json::json!(42));
        assert_eq!(val["issue_id"], serde_json::json!(9));
        assert_eq!(val["version_target_id"], serde_json::json!(81));
    }
}
