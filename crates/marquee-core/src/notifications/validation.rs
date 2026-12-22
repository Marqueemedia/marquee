//! Notification channel input validation, URL redaction, and credential-preservation guards.
//!
//! Owns pure validation helpers enforcing SSRF/metadata-IP checks, URL origin-change credential
//! binding, and redacted URL round-trip detection when editing existing notification channels.
//! Does *not* own DB access (`service.rs`) or outbound HTTP delivery (`marquee-integrations`).

use std::path::PathBuf;

use marquee_domain::NotificationChannelType;
use marquee_integrations::http::{redact_url_secrets, same_url_origin};
use marquee_integrations::notifications::{
    ChannelPublicConfig, ChannelSecretConfig, MAX_SCRIPT_TIMEOUT_SECS, MIN_SCRIPT_TIMEOUT_SECS,
    notification_channel_capabilities, parse_apprise_urls, validate_apprise_config_key,
    validate_custom_script_path, validate_email_recipients, validate_script_args,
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
    if caps.supports_apprise_tags
        && let Some(tags) = input.config.apprise_tags.as_deref()
    {
        if tags.chars().any(char::is_control) {
            return Err(CoreError::validation(
                "Apprise tags must not contain control characters",
                Some("config.apprise_tags"),
            ));
        }
        if tags.chars().count() > 512 {
            return Err(CoreError::validation(
                "Apprise tags must be at most 512 characters",
                Some("config.apprise_tags"),
            ));
        }
    }
    if input.channel_type == NotificationChannelType::Apprise {
        if let Some(fmt) = input
            .config
            .apprise_format
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !matches!(fmt.to_ascii_lowercase().as_str(), "text" | "markdown")
        {
            return Err(CoreError::validation(
                "Apprise format must be 'text' or 'markdown'",
                Some("config.apprise_format"),
            ));
        }
        if let Some(urls) = input
            .secrets
            .as_ref()
            .and_then(|s| s.apprise_urls.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if urls.contains('\0') {
                return Err(CoreError::validation(
                    "Apprise URLs must not contain NUL bytes",
                    Some("secrets.apprise_urls"),
                ));
            }
            if urls.chars().count() > 16_384 {
                return Err(CoreError::validation(
                    "Apprise URLs must be at most 16384 characters",
                    Some("secrets.apprise_urls"),
                ));
            }
        }
        if let Some(key) = input
            .secrets
            .as_ref()
            .and_then(|s| s.apprise_config_key.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            validate_apprise_config_key(key)
                .map_err(|msg| CoreError::validation(msg, Some("secrets.apprise_config_key")))?;
        }
    }
    if caps.requires_script_path
        && input
            .config
            .script_path
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Err(CoreError::validation(
            "Custom script path is required",
            Some("config.script_path"),
        ));
    }
    if caps.supports_script_args
        && let Some(args) = input.config.script_args.as_deref()
    {
        validate_script_args(args)
            .map_err(|msg| CoreError::validation(msg, Some("config.script_args")))?;
    }
    if caps.supports_script_timeout
        && let Some(timeout) = input.config.timeout_secs
        && !(MIN_SCRIPT_TIMEOUT_SECS..=MAX_SCRIPT_TIMEOUT_SECS).contains(&timeout)
    {
        return Err(CoreError::validation(
            format!(
                "Script timeout must be between {MIN_SCRIPT_TIMEOUT_SECS} and {MAX_SCRIPT_TIMEOUT_SECS} seconds"
            ),
            Some("config.timeout_secs"),
        ));
    }
    if caps.requires_recipients {
        let raw = input.config.recipients.as_deref().unwrap_or(&[]);
        validate_email_recipients(raw)
            .map_err(|msg| CoreError::validation(msg, Some("config.recipients")))?;
    }
    Ok(name)
}

/// Normalizes (`trim` + case-insensitive dedupe) `config.recipients` in place for Email channels.
pub(super) fn normalize_email_recipients_in_config(
    channel_type: NotificationChannelType,
    config: &mut ChannelPublicConfig,
) -> Result<(), CoreError> {
    if notification_channel_capabilities(channel_type).requires_recipients {
        let raw = config.recipients.as_deref().unwrap_or(&[]);
        let normalized = validate_email_recipients(raw)
            .map_err(|msg| CoreError::validation(msg, Some("config.recipients")))?;
        config.recipients = Some(normalized);
    }
    Ok(())
}

/// Offloads blocking filesystem metadata/canonicalization checks for Custom Script paths onto
/// `tokio::task::spawn_blocking` so async worker threads never block on disk I/O.
pub(super) async fn validate_custom_script_path_async(
    channel_type: NotificationChannelType,
    config: &ChannelPublicConfig,
    data_dir: Option<PathBuf>,
) -> Result<(), CoreError> {
    if !notification_channel_capabilities(channel_type).requires_script_path {
        return Ok(());
    }
    let script_path = config
        .script_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::validation("Custom script path is required", Some("config.script_path"))
        })?
        .to_string();
    tokio::task::spawn_blocking(move || {
        validate_custom_script_path(&script_path, data_dir.as_deref())
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Script path validation task failed: {e}")))?
    .map_err(|msg| CoreError::validation(msg, Some("config.script_path")))?;
    Ok(())
}

/// Verifies that all delivery-required fields for `channel_type` are populated and well-formed
/// before saving/testing a notification channel (preventing misconfigured channels from returning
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
                NotificationChannelType::Apprise => "Apprise API server URL is required",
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

    if channel_type == NotificationChannelType::Apprise {
        let has_urls = secrets
            .apprise_urls
            .as_deref()
            .is_some_and(|raw| !parse_apprise_urls(raw).is_empty());
        let config_key = secrets
            .apprise_config_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(key) = config_key {
            validate_apprise_config_key(key)
                .map_err(|msg| CoreError::validation(msg, Some("secrets.apprise_config_key")))?;
        }
        if !has_urls && config_key.is_none() {
            return Err(CoreError::validation(
                "Apprise requires either Notification URLs (stateless) or a Config Key (stateful)",
                Some("secrets.apprise_urls"),
            ));
        }
    }

    if caps.requires_script_path {
        if config
            .script_path
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            return Err(CoreError::validation(
                "Custom script path is required",
                Some("config.script_path"),
            ));
        }
        if let Some(args) = config.script_args.as_deref() {
            validate_script_args(args)
                .map_err(|msg| CoreError::validation(msg, Some("config.script_args")))?;
        }
        if let Some(timeout) = config.timeout_secs
            && !(MIN_SCRIPT_TIMEOUT_SECS..=MAX_SCRIPT_TIMEOUT_SECS).contains(&timeout)
        {
            return Err(CoreError::validation(
                format!(
                    "Script timeout must be between {MIN_SCRIPT_TIMEOUT_SECS} and {MAX_SCRIPT_TIMEOUT_SECS} seconds"
                ),
                Some("config.timeout_secs"),
            ));
        }
    }

    if caps.requires_recipients {
        let raw = config.recipients.as_deref().unwrap_or(&[]);
        validate_email_recipients(raw)
            .map_err(|msg| CoreError::validation(msg, Some("config.recipients")))?;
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
        || preserved(&existing.apprise_urls, incoming.map(|i| &i.apprise_urls))
        || preserved(
            &existing.apprise_config_key,
            incoming.map(|i| &i.apprise_config_key),
        )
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
