//! Saved and unsaved notification channel connectivity tests.
//!
//! Owns `test_channel`, `test_unsaved`, and actor-gated `*_for_actor` variants on
//! [`NotificationService`]. Does *not* own channel CRUD (`service.rs`) or outbox fan-out (`dispatch.rs`).
//! Invariants: decrypts and builds the target channel once per test, persists `build_channel` and
//! delivery failures into `last_status`/`last_error`, and scrubs secrets via `redact_secrets_in_text`.

use std::str::FromStr;

use marquee_db::entities::notification_channels;
use marquee_domain::{NotificationChannelId, NotificationChannelType};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::notifications::{NotificationEvent, NotificationPayload};
use sea_orm::EntityTrait;

use crate::auth::AuthPrincipal;
use crate::error::CoreError;

use super::service::NotificationService;
use super::types::{
    DetailedNotificationOutcome, NotificationDispatchOutcome, SaveNotificationChannelInput,
    classify_notification_error,
};
use super::validation::{
    validate_channel_input, validate_channel_ready_for_delivery, validate_custom_script_path_async,
};

impl NotificationService {
    /// Actor-gated test delivery for a saved channel, enforcing live-DB `CustomScript` Admin
    /// session and `Email` interactive session boundaries.
    pub async fn test_channel_for_actor(
        &self,
        principal: &AuthPrincipal,
        id: NotificationChannelId,
    ) -> Result<(), CoreError> {
        self.require_channel_actor_gate_readonly(principal, None, Some(id))
            .await?;
        self.test_channel(id).await
    }

    /// Actor-gated test delivery for an unsaved channel configuration, enforcing live-DB
    /// `CustomScript` Admin session and `Email` interactive session boundaries.
    pub async fn test_unsaved_for_actor(
        &self,
        principal: &AuthPrincipal,
        input: SaveNotificationChannelInput,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        self.require_channel_actor_gate_readonly(principal, Some(input.channel_type), existing_id)
            .await?;
        self.test_unsaved(input, existing_id).await
    }

    pub async fn test_channel(&self, id: NotificationChannelId) -> Result<(), CoreError> {
        let row = notification_channels::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Notification channel {id} not found")))?;
        let channel_type = NotificationChannelType::from_str(&row.channel_type)
            .map_err(|e| CoreError::Internal(anyhow::anyhow!(e.to_string())))?;
        Self::ensure_custom_script_allowed(channel_type)?;

        let public_config = match self.decrypt_public_config_for_id(row.id, &row.config_json) {
            Ok(c) => c,
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                self.persist_single_test_error(id, &row.name, safe_err)
                    .await;
                return Err(err);
            }
        };
        let secret_config = match self.decrypt_secrets_for_id(row.id, row.secret_config_enc.as_deref()) {
            Ok(s) => s,
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                self.persist_single_test_error(id, &row.name, safe_err)
                    .await;
                return Err(err);
            }
        };
        if let Err(err) = validate_channel_ready_for_delivery(channel_type, &public_config, &secret_config) {
            self.persist_single_test_error(id, &row.name, redact_secrets_in_text(&err.to_string()))
                .await;
            return Err(err);
        }
        if let Err(err) =
            validate_custom_script_path_async(channel_type, &public_config, self.data_dir.clone())
                .await
        {
            self.persist_single_test_error(id, &row.name, redact_secrets_in_text(&err.to_string()))
                .await;
            return Err(err);
        }

        // Build channel once from already-decrypted config/secrets (avoiding redundant DB/decrypt/SMTP work).
        let channel = match self
            .build_channel_for_type(
                channel_type,
                public_config,
                secret_config,
                row.allow_insecure_tls,
            )
            .await
        {
            Ok(ch) => ch,
            Err(err) => {
                let safe_err = redact_secrets_in_text(&err.to_string());
                self.persist_single_test_error(id, &row.name, safe_err)
                    .await;
                return Err(err);
            }
        };
        if channel_type == NotificationChannelType::Email
            && self
                .settings
                .as_ref()
                .is_none()
        {
            let err = CoreError::validation(
                "Outbound SMTP email is not enabled or configured in Settings → Notifications",
                Some("channel_type"),
            );
            self.persist_single_test_error(id, &row.name, err.to_string())
                .await;
            return Err(err);
        }

        let payload = NotificationPayload::new(
            NotificationEvent::Test,
            "Marquee Test Notification",
            "This is a test notification from Marquee.",
            None,
        );
        let detailed = match channel.send(&payload).await {
            Ok(()) => DetailedNotificationOutcome {
                outcome: NotificationDispatchOutcome {
                    channel_id: id,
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
                        channel_id: id,
                        channel_name: row.name.clone(),
                        ok: false,
                        error: Some(safe_err),
                    },
                    persist_status: true,
                    permanent,
                    retry_after,
                }
            }
        };
        self.persist_delivery_statuses(std::slice::from_ref(&detailed))
            .await;

        let outcome = detailed.outcome;
        if outcome.ok {
            Ok(())
        } else {
            Err(CoreError::External(
                outcome
                    .error
                    .unwrap_or_else(|| "Notification delivery failed".to_string()),
            ))
        }
    }

    async fn persist_single_test_error(
        &self,
        id: NotificationChannelId,
        name: &str,
        error: String,
    ) {
        self.persist_delivery_statuses(&[DetailedNotificationOutcome {
            outcome: NotificationDispatchOutcome {
                channel_id: id,
                channel_name: name.to_string(),
                ok: false,
                error: Some(error),
            },
            persist_status: true,
            permanent: true,
            retry_after: None,
        }])
        .await;
    }

    pub async fn test_unsaved(
        &self,
        input: SaveNotificationChannelInput,
        existing_id: Option<NotificationChannelId>,
    ) -> Result<(), CoreError> {
        Self::ensure_custom_script_allowed(input.channel_type)?;
        self.ensure_email_smtp_ready(input.channel_type).await?;
        let _name = validate_channel_input(&input)?;
        let (effective_config, secret_config) = if let Some(id) = existing_id {
            let existing = notification_channels::Entity::find_by_id(id.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Notification channel {id} not found"))
                })?;
            self.resolve_existing_channel_update(
                &existing,
                input.channel_type,
                input.allow_insecure_tls,
                &input.config,
                input.secrets.as_ref(),
            )?
        } else {
            (input.config, input.secrets.unwrap_or_default())
        };

        validate_channel_ready_for_delivery(
            input.channel_type,
            &effective_config,
            &secret_config,
        )?;
        validate_custom_script_path_async(
            input.channel_type,
            &effective_config,
            self.data_dir.clone(),
        )
        .await?;

        let channel = self
            .build_channel_for_type(
                input.channel_type,
                effective_config,
                secret_config,
                input.allow_insecure_tls,
            )
            .await?;
        let payload = NotificationPayload::new(
            NotificationEvent::Test,
            "Marquee Test Notification",
            "This is a test notification from Marquee.",
            None,
        );
        channel
            .send(&payload)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }
}
