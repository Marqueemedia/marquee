//! Mobile companion push settings validation, env resolution, and persistence.
//!
//! Owns [`validate_and_normalize_mobile_settings`], [`resolve_push_relay_url_from_env`],
//! [`resolve_push_relay_token_from_env`], and `SettingsService::{get_mobile, get_mobile_view,
//! update_mobile}`. Does *not* own push device registration or delivery (`crate::mobile_push`).
//! Invariants: UnifiedPush allowlist entries are normalized origins rejecting credentials, paths,
//! and cloud metadata IPs; `MARQUEE_METADATA_RELAY_TOKEN` is inherited only when push and
//! metadata relay URLs match identically so private tokens never leak to a different origin.

use marquee_db::acquire_tx_advisory_locks;
use marquee_integrations::http::reject_cloud_metadata_url;
use marquee_integrations::mobile_push::normalize_allowed_origin;
use secrecy::SecretString;
use url::Url;

use crate::error::CoreError;

use super::{
    CONFIG_KEY_MOBILE, MAX_UNIFIED_PUSH_ALLOWED_ORIGINS, MobileSettings, MobileSettingsView,
    SCHEMA_VERSION, SettingsService, validate_clean_url,
};

/// Validates, normalizes, and deduplicates `settings.mobile`.
pub fn validate_and_normalize_mobile_settings(input: &mut MobileSettings) -> Result<(), CoreError> {
    if input.unified_push_allowed_origins.len() > MAX_UNIFIED_PUSH_ALLOWED_ORIGINS * 4 {
        return Err(CoreError::validation(
            format!(
                "unified_push_allowed_origins input cannot exceed {} entries",
                MAX_UNIFIED_PUSH_ALLOWED_ORIGINS * 4
            ),
            Some("unified_push_allowed_origins"),
        ));
    }
    let mut normalized = Vec::with_capacity(
        input
            .unified_push_allowed_origins
            .len()
            .min(MAX_UNIFIED_PUSH_ALLOWED_ORIGINS),
    );
    for raw in &input.unified_push_allowed_origins {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let origin = normalize_allowed_origin(trimmed)
            .map_err(|e| CoreError::validation(e.to_string(), Some("unified_push_allowed_origins")))?;
        if !normalized.contains(&origin) {
            if normalized.len() >= MAX_UNIFIED_PUSH_ALLOWED_ORIGINS {
                return Err(CoreError::validation(
                    format!(
                        "unified_push_allowed_origins cannot exceed {MAX_UNIFIED_PUSH_ALLOWED_ORIGINS} entries"
                    ),
                    Some("unified_push_allowed_origins"),
                ));
            }
            normalized.push(origin);
        }
    }
    input.unified_push_allowed_origins = normalized;
    Ok(())
}

/// Resolves the runtime push relay base URL from `MARQUEE_PUSH_RELAY_URL`, falling back to
/// `metadata_relay_url` only when the env var is unset. Explicit disable keywords return `None`.
pub fn resolve_push_relay_url_from_env(metadata_relay_url: Option<&str>) -> Option<String> {
    match std::env::var("MARQUEE_PUSH_RELAY_URL") {
        Ok(raw) => {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty()
                || matches!(
                    trimmed.to_ascii_lowercase().as_str(),
                    "disabled" | "none" | "off" | "false" | "0"
                )
            {
                return None;
            }
            if let Err(err) = reject_cloud_metadata_url(trimmed) {
                tracing::warn!(
                    relay_url = %marquee_integrations::http::redact_url_secrets(trimmed),
                    error = %err,
                    "MARQUEE_PUSH_RELAY_URL rejected by metadata SSRF guard; disabling push relay"
                );
                return None;
            }
            match validate_clean_url(trimmed, "MARQUEE_PUSH_RELAY_URL") {
                Ok(clean) => {
                    let is_official_upstream = Url::parse(&clean)
                        .ok()
                        .and_then(|u| {
                            u.host_str()
                                .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
                        })
                        .is_some_and(|h| h == "api.themoviedb.org" || h == "api4.thetvdb.com");
                    if is_official_upstream {
                        tracing::warn!(
                            relay_url = %marquee_integrations::http::redact_url_secrets(&clean),
                            "MARQUEE_PUSH_RELAY_URL cannot point directly at official TMDB/TVDB hosts; disabling push relay"
                        );
                        None
                    } else {
                        Some(clean.trim_end_matches('/').to_string())
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        relay_url = %marquee_integrations::http::redact_url_secrets(trimmed),
                        error = %err,
                        "Invalid MARQUEE_PUSH_RELAY_URL; disabling push relay"
                    );
                    None
                }
            }
        }
        Err(_) => metadata_relay_url.map(|s| s.trim().trim_end_matches('/').to_string()),
    }
}

/// Resolves an optional Bearer token for push relay requests from `MARQUEE_PUSH_RELAY_TOKEN`.
/// Inherits `metadata_relay_token` strictly when `MARQUEE_PUSH_RELAY_TOKEN` is unset AND
/// `push_relay_url` matches `metadata_relay_url` identically.
pub fn resolve_push_relay_token_from_env(
    push_relay_url: Option<&str>,
    metadata_relay_url: Option<&str>,
    metadata_relay_token: Option<&SecretString>,
) -> Option<SecretString> {
    if let Ok(raw) = std::env::var("MARQUEE_PUSH_RELAY_TOKEN") {
        let trimmed = raw.trim();
        return (!trimmed.is_empty()).then(|| SecretString::from(trimmed.to_string()));
    }
    fn norm(opt: Option<&str>) -> Option<&str> {
        opt.map(|s| s.trim().trim_end_matches('/'))
    }
    if let (Some(push_url), Some(meta_url)) = (norm(push_relay_url), norm(metadata_relay_url))
        && push_url == meta_url
    {
        return metadata_relay_token.cloned();
    }
    None
}

impl SettingsService {
    /// Returns persisted `settings.mobile`, defaulting to relay enabled, empty allowlist, and
    /// `include_mobile_deep_links = false`.
    pub async fn get_mobile(&self) -> Result<MobileSettings, CoreError> {
        Ok(self
            .config
            .get_json::<MobileSettings>(CONFIG_KEY_MOBILE)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    /// Returns `settings.mobile` augmented with live runtime push relay status flags.
    pub async fn get_mobile_view(&self) -> Result<MobileSettingsView, CoreError> {
        let cfg = self.get_mobile().await?;
        let relay_url_configured = self.push_relay_url().is_some();
        Ok(MobileSettingsView {
            relay_effective_enabled: cfg.push_relay_enabled && relay_url_configured,
            push_relay_enabled: cfg.push_relay_enabled,
            unified_push_allowed_origins: cfg.unified_push_allowed_origins,
            include_mobile_deep_links: cfg.include_mobile_deep_links,
            relay_url_configured,
            relay_auth_configured: self.has_push_relay_token(),
        })
    }

    /// Validates, normalizes, and persists `settings.mobile` atomically.
    pub async fn update_mobile(
        &self,
        mut input: MobileSettings,
    ) -> Result<MobileSettingsView, CoreError> {
        validate_and_normalize_mobile_settings(&mut input)?;
        let config = self.config.clone();
        self.config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let input = input.clone();
                Box::pin(async move {
                    let lock_key = format!("setting:{CONFIG_KEY_MOBILE}");
                    acquire_tx_advisory_locks(tx, &[&lock_key]).await?;
                    config
                        .upsert_json_tx(tx, CONFIG_KEY_MOBILE, &input, SCHEMA_VERSION)
                        .await?;
                    Ok::<(), CoreError>(())
                })
            })
            .await?;
        self.config.invalidate_key(CONFIG_KEY_MOBILE).await;
        self.get_mobile_view().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_settings_validation_normalizes_and_dedups_origins() {
        let mut s = MobileSettings {
            push_relay_enabled: true,
            unified_push_allowed_origins: vec![
                "  HTTPS://Ntfy.Lan:8443/  ".to_string(),
                "https://ntfy.lan:8443".to_string(),
                "http://10.0.0.5:8080".to_string(),
                "   ".to_string(),
            ],
            include_mobile_deep_links: false,
        };
        validate_and_normalize_mobile_settings(&mut s).unwrap();
        assert_eq!(
            s.unified_push_allowed_origins,
            vec!["https://ntfy.lan:8443", "http://10.0.0.5:8080"]
        );

        let mut with_path = MobileSettings {
            unified_push_allowed_origins: vec!["https://ntfy.lan/topic".to_string()],
            ..Default::default()
        };
        assert!(validate_and_normalize_mobile_settings(&mut with_path).is_err());

        let mut with_meta = MobileSettings {
            unified_push_allowed_origins: vec!["http://169.254.169.254".to_string()],
            ..Default::default()
        };
        assert!(validate_and_normalize_mobile_settings(&mut with_meta).is_err());

        let mut too_many = MobileSettings {
            unified_push_allowed_origins: (0..=MAX_UNIFIED_PUSH_ALLOWED_ORIGINS)
                .map(|i| format!("https://up-{i}.example.test"))
                .collect(),
            ..Default::default()
        };
        assert!(validate_and_normalize_mobile_settings(&mut too_many).is_err());
    }

    #[test]
    fn push_relay_token_inherits_only_when_origins_match() {
        let tok = SecretString::from("shared-secret".to_string());
        let same = resolve_push_relay_token_from_env(
            Some("https://relay.example.test/"),
            Some("https://relay.example.test"),
            Some(&tok),
        );
        assert!(same.is_some());

        let diff = resolve_push_relay_token_from_env(
            Some("https://push-other.example.test"),
            Some("https://relay.example.test"),
            Some(&tok),
        );
        assert!(diff.is_none());
    }
}
