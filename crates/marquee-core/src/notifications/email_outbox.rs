//! Transactional outbox consumer for `OUTBOX_TOPIC_EMAIL_SEND` (direct-to-user emails).
//!
//! Owns [`EmailOutboxHandler`], delivering per-requester status update emails (`request_approved`,
//! `request_declined`, `request_available`) directly to a user's account email via the shared
//! global SMTP transport when SMTP is enabled and the user has not opted out.
//! Does *not* own admin notification channel fan-out (`notifications::outbox`) or invite email
//! decryption (`invites::email`).
//! Invariants: strictly Core Kernel (zero sidecar imports); never holds a DB write transaction
//! across SMTP I/O; skips gracefully when SMTP is disabled or user is disabled/opted out.

use std::str::FromStr;

use async_trait::async_trait;
use marquee_domain::UserId;
use marquee_integrations::notifications::{NotificationEvent, NotificationPayload};
use marquee_integrations::{EmailMessage, render_notification_email, validate_email_address};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::iam::IamService;
use crate::outbox::{OUTBOX_TOPIC_EMAIL_SEND, OutboxDispatchError, OutboxHandler};
use crate::settings::SettingsService;

/// Outbox consumer for `OUTBOX_TOPIC_EMAIL_SEND`.
pub struct EmailOutboxHandler {
    settings: SettingsService,
    iam: IamService,
}

impl EmailOutboxHandler {
    pub fn new(settings: SettingsService, iam: IamService) -> Self {
        Self { settings, iam }
    }

    fn parse_event(raw: &str) -> NotificationEvent {
        match raw.trim().to_ascii_lowercase().as_str() {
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
impl OutboxHandler for EmailOutboxHandler {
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
        if topic != OUTBOX_TOPIC_EMAIL_SEND {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(OutboxDispatchError::transient("Email dispatch cancelled", None).into());
        }

        let Some(smtp) = self.settings.build_smtp_client().await? else {
            return Ok(());
        };

        let kind = payload
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("user_notification");
        if kind != "user_notification" {
            return Ok(());
        }

        let Some(uid_raw) = payload.get("user_id").and_then(Value::as_str) else {
            return Ok(());
        };
        let Ok(user_id) = UserId::from_str(uid_raw) else {
            return Ok(());
        };

        let Some(target) = self.iam.get_user_email_notification_target(user_id).await? else {
            return Ok(());
        };
        if !target.email_notifications_enabled {
            return Ok(());
        }
        let Ok(valid_email) = validate_email_address(&target.email) else {
            return Ok(());
        };

        let event_str = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("request_available");
        let event = Self::parse_event(event_str);
        let title = payload
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Marquee Update");
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(title);

        let general = self.settings.get_general().await?;
        let notif = NotificationPayload::new(event, title, message, None);
        let rendered = render_notification_email(&general.instance_name, &notif);

        let email_msg = EmailMessage {
            to: vec![valid_email],
            subject: rendered.subject,
            text_body: rendered.text_body,
            html_body: Some(rendered.html_body),
        };
        let send_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(OutboxDispatchError::transient("Email dispatch cancelled", None).into());
            }
            r = smtp.send_email(&email_msg) => r,
        };

        match send_res {
            Ok(()) => Ok(()),
            Err(err) if err.is_permanent() => {
                Err(OutboxDispatchError::permanent(err.to_string()).into())
            }
            Err(err) => Err(OutboxDispatchError::transient(err.to_string(), None).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use serde_json::json;
    use tempfile::TempDir;

    use crate::auth::SetupRequest;
    use crate::crypto::SecretKey;
    use crate::runtime::AppRuntime;

    #[tokio::test]
    async fn email_outbox_handler_skips_gracefully_when_smtp_disabled() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("email_outbox.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let rt = AppRuntime::new(pools, key);

        let (admin, _) = rt
            .auth
            .initial_setup(
                SetupRequest {
                    username: "admin".to_string(),
                    email: Some("admin@example.com".to_string()),
                    password: secrecy::SecretString::from("CorrectHorseBatteryStaple123!".to_string()),
                },
                None,
                None,
            )
            .await
            .unwrap();

        let handler = EmailOutboxHandler::new(rt.settings.clone(), rt.iam.clone());
        handler
            .dispatch(
                OUTBOX_TOPIC_EMAIL_SEND,
                &json!({
                    "kind": "user_notification",
                    "event": "request_approved",
                    "user_id": admin.user_id.to_string(),
                    "title": "Request Approved: Dune",
                    "message": "Your request for 'Dune' has been approved.",
                }),
            )
            .await
            .expect("disabled SMTP should skip cleanly");
    }

    #[tokio::test]
    async fn email_outbox_handler_respects_user_email_opt_out_even_when_smtp_enabled() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("email_outbox_optout.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let rt = AppRuntime::new(pools, key);

        let (admin, _) = rt
            .auth
            .initial_setup(
                SetupRequest {
                    username: "admin".to_string(),
                    email: Some("admin@example.com".to_string()),
                    password: secrecy::SecretString::from("CorrectHorseBatteryStaple123!".to_string()),
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Enable SMTP pointing at an unreachable local port; if opt-out were ignored,
        // dispatch would attempt a TCP connection and fail.
        rt.settings
            .update_email(crate::UpdateEmailSettingsInput {
                settings: crate::EmailSettings {
                    enabled: true,
                    host: "127.0.0.1".to_string(),
                    port: 1,
                    encryption: marquee_integrations::SmtpEncryption::None,
                    from_address: "marquee@example.com".to_string(),
                    from_name: "Marquee".to_string(),
                    reply_to: None,
                    allow_insecure_tls: false,
                },
                username: None,
                password: None,
            })
            .await
            .unwrap();

        rt.iam
            .update_user_preferences(
                admin.user_id,
                json!({ "email_notifications_enabled": false }),
            )
            .await
            .unwrap();

        let handler = EmailOutboxHandler::new(rt.settings.clone(), rt.iam.clone());
        handler
            .dispatch(
                OUTBOX_TOPIC_EMAIL_SEND,
                &json!({
                    "kind": "user_notification",
                    "event": "request_approved",
                    "user_id": admin.user_id.to_string(),
                    "title": "Request Approved: Dune",
                    "message": "Your request for 'Dune' has been approved.",
                }),
            )
            .await
            .expect("opted-out user must skip before attempting SMTP connect");
    }
}
