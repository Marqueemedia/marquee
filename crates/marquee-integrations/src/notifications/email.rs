//! Email notification channel target adapter using the shared `rustls` SMTP transport.
//!
//! Owns [`EmailChannel`] and [`validate_email_recipients`], rendering [`NotificationPayload`]
//! alerts via `crate::email::render_notification_email` and delivering them through [`SmtpClient`].
//! Does *not* own SMTP credential storage (`marquee-core::settings::email`) or channel CRUD
//! (`marquee-core::notifications`).

use std::collections::HashSet;

use anyhow::Result;
use async_trait::async_trait;

use crate::email::{
    EmailMessage, SmtpClient, SmtpError, render_notification_email, validate_email_address,
};

use super::{ChannelPublicConfig, NotificationChannel, NotificationPayload};

/// Maximum number of recipient addresses allowed on a single Email notification channel.
pub const MAX_EMAIL_RECIPIENTS: usize = 20;
/// Upper bound on raw recipient entries accepted before deduplication/trimming.
const MAX_RAW_EMAIL_RECIPIENT_ENTRIES: usize = 64;

/// Validates and deduplicates recipient email addresses for an Email notification channel.
pub fn validate_email_recipients(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.len() > MAX_RAW_EMAIL_RECIPIENT_ENTRIES {
        return Err(format!(
            "Email notification channels accept at most {MAX_RAW_EMAIL_RECIPIENT_ENTRIES} recipient entries"
        ));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let valid = validate_email_address(trimmed).map_err(|e| e.to_string())?;
        let key = valid.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(valid);
        }
    }
    if out.is_empty() {
        return Err("At least one valid recipient email address is required".to_string());
    }
    if out.len() > MAX_EMAIL_RECIPIENTS {
        return Err(format!(
            "Email notification channels support at most {MAX_EMAIL_RECIPIENTS} recipients"
        ));
    }
    Ok(out)
}

/// Notification channel delivering alerts over the shared outbound SMTP transport.
#[derive(Debug, Clone)]
pub struct EmailChannel {
    smtp: Option<SmtpClient>,
    instance_name: String,
    public_config: ChannelPublicConfig,
}

impl EmailChannel {
    /// Constructs an [`EmailChannel`] backed by a configured [`SmtpClient`].
    pub fn new(
        smtp: SmtpClient,
        instance_name: impl Into<String>,
        public_config: ChannelPublicConfig,
    ) -> Self {
        Self {
            smtp: Some(smtp),
            instance_name: instance_name.into(),
            public_config,
        }
    }

    /// Constructs a placeholder [`EmailChannel`] when no SMTP transport is configured.
    /// Calling `send` returns a permanent [`SmtpError::InvalidConfig`] error.
    pub fn unconfigured(public_config: ChannelPublicConfig) -> Self {
        Self {
            smtp: None,
            instance_name: "Marquee".to_string(),
            public_config,
        }
    }
}

#[async_trait]
impl NotificationChannel for EmailChannel {
    async fn send(&self, payload: &NotificationPayload) -> Result<()> {
        let Some(ref smtp) = self.smtp else {
            return Err(SmtpError::InvalidConfig(
                "Outbound SMTP email is not enabled or configured in Settings -> Notifications"
                    .to_string(),
            )
            .into());
        };
        let raw_recipients = self.public_config.recipients.as_deref().unwrap_or(&[]);
        let recipients = validate_email_recipients(raw_recipients)
            .map_err(SmtpError::InvalidConfig)?;
        let rendered = render_notification_email(&self.instance_name, payload);
        smtp.send_email(&EmailMessage {
            to: recipients,
            subject: rendered.subject,
            text_body: rendered.text_body,
            html_body: Some(rendered.html_body),
        })
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::NotificationEvent;

    #[test]
    fn validate_email_recipients_dedupes_and_enforces_limits() {
        let ok = validate_email_recipients(&[
            " Alice@Example.com ".to_string(),
            "alice@example.com".to_string(),
            "bob@example.com".to_string(),
        ])
        .unwrap();
        assert_eq!(ok.len(), 2);

        assert!(validate_email_recipients(&[]).is_err());
        assert!(validate_email_recipients(&["not-an-email".to_string()]).is_err());

        let too_many: Vec<String> = (0..=MAX_EMAIL_RECIPIENTS)
            .map(|i| format!("user{i}@example.com"))
            .collect();
        assert!(validate_email_recipients(&too_many).is_err());
    }

    #[tokio::test]
    async fn unconfigured_email_channel_returns_permanent_smtp_error() {
        let ch = EmailChannel::unconfigured(ChannelPublicConfig {
            recipients: Some(vec!["admin@example.com".to_string()]),
            ..Default::default()
        });
        let payload = NotificationPayload::new(NotificationEvent::Test, "Test", "Hello", None);
        let err = ch.send(&payload).await.unwrap_err();
        let smtp_err = err.downcast_ref::<SmtpError>().expect("SmtpError");
        assert!(smtp_err.is_permanent());
    }
}
