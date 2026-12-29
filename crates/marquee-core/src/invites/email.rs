//! Transactional outbox consumer for `OUTBOX_TOPIC_INVITE_EMAIL` (sidecar).
//!
//! Owns [`InviteEmailOutboxHandler`], decrypting `user_invites.code_enc` at dispatch time so
//! plaintext invite codes are never persisted in `outbox_events`. Skips delivery cleanly if the
//! invite was revoked, expired, or used up before dispatch.
//! Does *not* own SMTP settings persistence (`settings::email`) or invite CRUD (`invites::service`).
//! Invariants: never logs or leaks plaintext invite codes or invite URLs in tracing or error messages.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use marquee_db::DbPools;
use marquee_db::entities::user_invites;
use marquee_integrations::{
    EmailMessage, InviteEmailParams, render_invite_email, validate_email_address,
};
use sea_orm::EntityTrait;
use secrecy::ExposeSecret;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::crypto::SecretKey;
use crate::outbox::{OUTBOX_TOPIC_INVITE_EMAIL, OutboxDispatchError, OutboxHandler};
use crate::requests::{CONFIG_KEY_REQUESTS_SETTINGS, RequestSettings};
use crate::settings::SettingsService;

use super::preview::compute_invite_status;
use super::types::InviteStatus;
use super::{user_invite_code_aad, verify_inviter_authority_conn};

/// Outbox consumer for `OUTBOX_TOPIC_INVITE_EMAIL`.
pub struct InviteEmailOutboxHandler {
    db: DbPools,
    secret_key: Arc<SecretKey>,
    settings: SettingsService,
}

impl InviteEmailOutboxHandler {
    pub fn new(db: DbPools, secret_key: Arc<SecretKey>, settings: SettingsService) -> Self {
        Self {
            db,
            secret_key,
            settings,
        }
    }
}

#[async_trait]
impl OutboxHandler for InviteEmailOutboxHandler {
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
        if topic != OUTBOX_TOPIC_INVITE_EMAIL {
            return Ok(());
        }
        if cancel.is_cancelled() {
            return Err(
                OutboxDispatchError::transient("Invite email dispatch cancelled", None).into(),
            );
        }

        let Some(invite_id) = payload.get("invite_id").and_then(Value::as_i64) else {
            return Err(OutboxDispatchError::permanent("Missing invite_id in outbox payload").into());
        };
        let Some(raw_recipient) = payload.get("recipient_email").and_then(Value::as_str) else {
            return Err(
                OutboxDispatchError::permanent("Missing recipient_email in outbox payload").into(),
            );
        };
        let recipient_email = validate_email_address(raw_recipient)
            .map_err(|e| OutboxDispatchError::permanent(e.to_string()))?;

        let Some(row) = user_invites::Entity::find_by_id(invite_id)
            .one(self.db.read().conn())
            .await?
        else {
            // Invite was deleted before dispatch — nothing to send.
            return Ok(());
        };
        let req_settings: RequestSettings = self
            .settings
            .config_store()
            .get_json::<RequestSettings>(CONFIG_KEY_REQUESTS_SETTINGS)
            .await?
            .map(|(_, cfg)| cfg)
            .unwrap_or_default();
        if compute_invite_status(&row, Utc::now()) != InviteStatus::Active
            || !verify_inviter_authority_conn(self.db.read().conn(), &req_settings, &row).await?
        {
            // Invite was revoked, expired, redeemed, or inviter lost authority before dispatch.
            return Ok(());
        }
        let Some(ref code_enc) = row.code_enc else {
            return Err(
                OutboxDispatchError::permanent("Invite has no encrypted code available").into(),
            );
        };
        let aad = user_invite_code_aad(row.id);
        let raw_code = self
            .secret_key
            .decrypt_with_aad(code_enc, aad.as_bytes())
            .map_err(|_| OutboxDispatchError::permanent("Failed to decrypt invite code"))?;

        let general = self.settings.get_general().await?;
        let public_url = general.public_url.trim().trim_end_matches('/');
        if public_url.is_empty() {
            return Err(OutboxDispatchError::permanent(
                "Public URL is not configured in Settings -> General",
            )
            .into());
        }
        let Some(smtp) = self.settings.build_smtp_client().await? else {
            return Err(OutboxDispatchError::permanent(
                "Outbound SMTP email is not enabled or configured in Settings -> Notifications",
            )
            .into());
        };

        let invite_url = format!("{public_url}/invite/{}", raw_code.expose_secret());
        let role_name = payload
            .get("role_name")
            .and_then(Value::as_str)
            .unwrap_or("Member");
        let invited_by = payload.get("invited_by").and_then(Value::as_str);
        let expires_label = row
            .expires_at
            .map(|ts| ts.with_timezone(&Utc).format("%Y-%m-%d %H:%M UTC").to_string());

        let rendered = render_invite_email(&InviteEmailParams {
            instance_name: &general.instance_name,
            invite_url: &invite_url,
            role_name,
            invited_by,
            expires_label: expires_label.as_deref(),
        });

        let email_msg = EmailMessage {
            to: vec![recipient_email],
            subject: rendered.subject,
            text_body: rendered.text_body,
            html_body: Some(rendered.html_body),
        };
        let send_res = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(OutboxDispatchError::transient("Invite email dispatch cancelled", None).into());
            }
            r = smtp.send_email(&email_msg) => r,
        };

        match send_res {
            Ok(()) => Ok(()),
            Err(err) => {
                // Scrub the plaintext invite code/URL and any embedded credentials from SMTP errors.
                let scrubbed = err
                    .to_string()
                    .replace(&invite_url, "[REDACTED_INVITE_URL]")
                    .replace(raw_code.expose_secret(), "[REDACTED_INVITE_CODE]");
                let safe_msg = marquee_integrations::http::redact_secrets_in_text(&scrubbed);
                if err.is_permanent() {
                    Err(OutboxDispatchError::permanent(safe_msg).into())
                } else {
                    Err(OutboxDispatchError::transient(safe_msg, None).into())
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_db::entities::outbox_events;
    use marquee_integrations::SmtpEncryption;
    use sea_orm::{ColumnTrait, QueryFilter};
    use tempfile::TempDir;

    use crate::auth::{AuditContext, SetupRequest};
    use crate::invites::CreateInviteInput;
    use crate::runtime::AppRuntime;
    use crate::settings::{EmailSettings, GeneralSettings, UpdateEmailSettingsInput};

    #[tokio::test]
    async fn create_invite_with_send_email_enqueues_outbox_without_plaintext_code() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("invite_email.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let rt = AppRuntime::new(pools.clone(), key.clone());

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

        // Fails before SMTP & public_url are configured.
        assert!(
            rt.invites
                .create_invite(
                    &admin,
                    CreateInviteInput {
                        allow_local: true,
                        allow_plex: false,
                        email: Some("friend@example.com".to_string()),
                        send_email: true,
                        ..Default::default()
                    },
                    AuditContext::default(),
                )
                .await
                .is_err()
        );

        // Configure public_url + enabled SMTP.
        rt.settings
            .update_general(GeneralSettings {
                public_url: "https://marquee.example.com".to_string(),
                ..Default::default()
            })
            .await
            .unwrap();
        rt.settings
            .update_email(UpdateEmailSettingsInput {
                settings: EmailSettings {
                    enabled: true,
                    host: "127.0.0.1".to_string(),
                    port: 1025,
                    encryption: SmtpEncryption::None,
                    from_address: "noreply@example.com".to_string(),
                    ..Default::default()
                },
                username: None,
                password: None,
            })
            .await
            .unwrap();

        let created = rt
            .invites
            .create_invite(
                &admin,
                CreateInviteInput {
                    allow_local: true,
                    allow_plex: false,
                    email: Some("friend@example.com".to_string()),
                    send_email: true,
                    ..Default::default()
                },
                AuditContext::default(),
            )
            .await
            .unwrap();
        let raw_code = created.code.clone().expect("active invite code");

        let rows = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_INVITE_EMAIL))
            .all(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(
            !rows[0].payload_json.contains(&raw_code),
            "plaintext invite code must NEVER appear in outbox_events"
        );
        assert!(rows[0].payload_json.contains("friend@example.com"));

        // Revoking the invite before dispatch causes InviteEmailOutboxHandler to skip cleanly.
        rt.invites
            .revoke_invite(&admin, created.id, AuditContext::default())
            .await
            .unwrap();
        let handler = InviteEmailOutboxHandler::new(pools, key, rt.settings.clone());
        let payload: Value = serde_json::from_str(&rows[0].payload_json).unwrap();
        handler
            .dispatch(OUTBOX_TOPIC_INVITE_EMAIL, &payload)
            .await
            .expect("revoked invite should skip cleanly without error");
    }
}
