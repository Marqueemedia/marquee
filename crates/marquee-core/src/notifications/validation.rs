//! Notification channel input validation, URL redaction, and credential-preservation guards.
//!
//! Owns pure validation helpers enforcing SSRF/metadata-IP checks, URL origin-change credential
//! binding, and redacted URL round-trip detection when editing existing notification channels.
//! Does *not* own DB access (`service.rs`) or outbound HTTP delivery (`marquee-integrations`).

use marquee_domain::NotificationChannelType;
use marquee_integrations::http::{redact_url_secrets, same_url_origin};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, notification_channel_capabilities,
};

use crate::error::CoreError;

use super::types::SaveNotificationChannelInput;

pub(super) fn redact_display_url(raw: &str) -> String {
    let redacted = redact_url_secrets(raw);
    if !raw.trim().ends_with('/') && !redacted.contains('?') && !redacted.contains('#') {
        redacted.trim_end_matches('/').to_string()
    } else {
        redacted
    }
}

pub(super) fn url_contains_secrets(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return true;
    };
    redact_url_secrets(trimmed) != parsed.to_string()
}

pub(super) fn validate_channel_input(
    input: &SaveNotificationChannelInput,
) -> Result<String, CoreError> {
    let name = input.name.trim().to_string();
    let name_chars = name.chars().count();
    if name_chars == 0 || name_chars > 128 {
        return Err(CoreError::validation(
            "Notification channel name must be between 1 and 128 characters",
            Some("name"),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Notification channel name must not contain control characters",
            Some("name"),
        ));
    }
    let caps = notification_channel_capabilities(input.channel_type);
    if let Some(url) = input
        .config
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_webhook_url(url, "config.url", true)?;
    }
    if let Some(wh) = input
        .secrets
        .as_ref()
        .and_then(|s| s.webhook_url.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_webhook_url(wh, "secrets.webhook_url", false)?;
    }
    if caps.supports_username
        && let Some(username) = input.config.username.as_deref()
        && username.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "Notification channel username must not contain control characters",
            Some("config.username"),
        ));
    }
    if caps.requires_chat_id
        && let Some(chat_id) = input.config.chat_id.as_deref()
        && chat_id.chars().any(char::is_control)
    {
        return Err(CoreError::validation(
            "Notification channel chat_id must not contain control characters",
            Some("config.chat_id"),
        ));
    }
    Ok(name)
}

/// Verifies that all delivery-required fields for `channel_type` are populated and well-formed
/// before attempting a live test notification (preventing misconfigured channels from returning
/// `503 Service Unavailable`).
pub(super) fn validate_channel_ready_for_delivery(
    channel_type: NotificationChannelType,
    config: &ChannelPublicConfig,
    secrets: &ChannelSecretConfig,
) -> Result<(), CoreError> {
    let caps = notification_channel_capabilities(channel_type);

    if caps.requires_url {
        let Some(url) = config.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            let msg = match channel_type {
                NotificationChannelType::Ntfy => "ntfy topic URL is required",
                NotificationChannelType::Gotify => "Gotify server URL is required",
                _ => "Webhook URL is required",
            };
            return Err(CoreError::validation(msg, Some("config.url")));
        };
        validate_webhook_url(url, "config.url", false)?;
    }

    if caps.requires_webhook_url_secret {
        let Some(wh) = secrets
            .webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let msg = match channel_type {
                NotificationChannelType::Discord => "Discord webhook URL is required",
                _ => "Webhook URL secret is required",
            };
            return Err(CoreError::validation(msg, Some("secrets.webhook_url")));
        };
        validate_webhook_url(wh, "secrets.webhook_url", false)?;
    }

    if caps.requires_token {
        let Some(token) = secrets
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            let msg = match channel_type {
                NotificationChannelType::Gotify => "Gotify app token is required",
                NotificationChannelType::Pushover => "Pushover API token is required",
                NotificationChannelType::Telegram => "Telegram bot token is required",
                _ => "API token is required",
            };
            return Err(CoreError::validation(msg, Some("secrets.token")));
        };
        if channel_type == NotificationChannelType::Telegram
            && (token.contains("..")
                || token.chars().any(|c| {
                    c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '/' | '\\')
                }))
        {
            return Err(CoreError::validation(
                "Telegram bot token contains invalid URL characters",
                Some("secrets.token"),
            ));
        }
    }

    if caps.requires_chat_id
        && config
            .chat_id
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Err(CoreError::validation(
            "Telegram chat ID is required",
            Some("config.chat_id"),
        ));
    }

    if caps.requires_user_key
        && secrets
            .user_key
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Err(CoreError::validation(
            "Pushover user key is required",
            Some("secrets.user_key"),
        ));
    }

    Ok(())
}

pub(super) fn notification_url_origin_changed(
    old_url: Option<&str>,
    new_url: Option<&str>,
) -> bool {
    let old_clean = old_url.map(str::trim).filter(|s| !s.is_empty());
    let new_clean = new_url.map(str::trim).filter(|s| !s.is_empty());
    match (old_clean, new_clean) {
        (None, None) => false,
        (Some(a), Some(b)) => !same_url_origin(a, b),
        (None, Some(_)) | (Some(_), None) => true,
    }
}

pub(super) fn resolve_effective_public_config(
    existing: &ChannelPublicConfig,
    incoming: &ChannelPublicConfig,
) -> (ChannelPublicConfig, bool) {
    let mut effective = incoming.clone();
    let preserved = match (
        existing.url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        incoming.url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(existing_raw), Some(submitted))
            if url_contains_secrets(existing_raw)
                && same_url_origin(existing_raw, submitted)
                && (submitted == redact_url_secrets(existing_raw)
                    || submitted == redact_display_url(existing_raw)) =>
        {
            effective.url = Some(existing_raw.to_string());
            true
        }
        _ => false,
    };
    (effective, preserved)
}

pub(super) fn preserves_stored_channel_credentials(
    existing: &ChannelSecretConfig,
    incoming: Option<&ChannelSecretConfig>,
) -> bool {
    let has_str = |opt: &Option<String>| opt.as_deref().is_some_and(|s| !s.trim().is_empty());
    let preserved = |existing_field: &Option<String>,
                     incoming_field: Option<&Option<String>>| {
        has_str(existing_field) && incoming_field.is_none_or(Option::is_none)
    };
    preserved(&existing.token, incoming.map(|i| &i.token))
        || preserved(&existing.user_key, incoming.map(|i| &i.user_key))
        || preserved(&existing.signing_secret, incoming.map(|i| &i.signing_secret))
}

pub(super) fn preserves_any_stored_channel_credentials(
    existing: &ChannelSecretConfig,
    incoming: Option<&ChannelSecretConfig>,
) -> bool {
    let has_str = |opt: &Option<String>| opt.as_deref().is_some_and(|s| !s.trim().is_empty());
    let preserved = |existing_field: &Option<String>,
                     incoming_field: Option<&Option<String>>| {
        has_str(existing_field) && incoming_field.is_none_or(Option::is_none)
    };
    preserved(&existing.webhook_url, incoming.map(|i| &i.webhook_url))
        || preserves_stored_channel_credentials(existing, incoming)
}

pub(super) fn validate_webhook_url(
    raw: &str,
    field: &str,
    reject_embedded_creds: bool,
) -> Result<(), CoreError> {
    if raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "Webhook URL must not contain control characters",
            Some(field),
        ));
    }
    let parsed = url::Url::parse(raw)
        .map_err(|e| CoreError::validation(format!("Invalid URL: {e}"), Some(field)))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::validation(
            "Webhook URL must use http or https",
            Some(field),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::validation(
            "Webhook URL must include a host",
            Some(field),
        ));
    }
    if reject_embedded_creds && (!parsed.username().is_empty() || parsed.password().is_some()) {
        return Err(CoreError::validation(
            "Public config URL must not contain embedded username or password credentials",
            Some(field),
        ));
    }
    marquee_integrations::http::reject_cloud_metadata_url(raw)
        .map_err(|e| CoreError::validation(e.to_string(), Some(field)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_change_and_credential_preservation_checks() {
        assert!(!notification_url_origin_changed(None, None));
        assert!(!notification_url_origin_changed(
            Some("https://hooks.example.com/a"),
            Some("https://hooks.example.com/b")
        ));
        assert!(notification_url_origin_changed(
            Some("https://hooks.example.com/a"),
            Some("https://evil.example.com/a")
        ));
        assert!(notification_url_origin_changed(
            None,
            Some("https://evil.example.com/a")
        ));

        let existing = ChannelSecretConfig {
            signing_secret: Some("hmac-1".to_string()),
            ..Default::default()
        };
        assert!(preserves_stored_channel_credentials(&existing, None));
        assert!(preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig::default())
        ));
        // Explicitly clearing signing_secret via Some("") does NOT preserve it.
        assert!(!preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig {
                signing_secret: Some(String::new()),
                ..Default::default()
            })
        ));
        // Explicitly supplying a new signing_secret does NOT preserve the old one.
        assert!(!preserves_stored_channel_credentials(
            &existing,
            Some(&ChannelSecretConfig {
                signing_secret: Some("new-secret".to_string()),
                ..Default::default()
            })
        ));
    }
}
