//! Persistent outbound SMTP email settings, validation, and connectivity testing.
//!
//! Owns `SettingsService::{get_email, get_email_raw, get_email_secrets, update_email,
//! test_email}` plus `validate_and_normalize_email_settings`. Does *not* own SMTP wire
//! transport (`marquee-integrations::email`) or outbox delivery (`outbox`).
//! Invariants: changing SMTP `host` or `port` never silently reuses a stored password;
//! secrets are stored AEAD-encrypted under `settings.email.secrets` via `ConfigStore`.

use std::time::Instant;

use marquee_db::acquire_tx_advisory_locks;
use marquee_integrations::{
    EmailMessage, SmtpClient, SmtpConfig, SmtpEncryption, SmtpSecrets, render_test_email,
    sanitize_header_value, validate_email_address, validate_smtp_host,
};
use secrecy::{ExposeSecret, SecretString};

use crate::error::CoreError;

use super::{
    CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS, EmailSecrets, EmailSettings, EmailSettingsView,
    EmailTestOutcome, SCHEMA_VERSION, SettingsService, UpdateEmailSettingsInput,
    validate_optional_secret,
};

/// Validates and normalizes `EmailSettings` in place.
///
/// Shared by both `SettingsService::update_email` and backup restore validation.
pub fn validate_and_normalize_email_settings(settings: &mut EmailSettings) -> Result<(), CoreError> {
    settings.host = settings.host.trim().to_string();
    settings.from_address = settings.from_address.trim().to_string();
    settings.from_name = sanitize_header_value(&settings.from_name);
    if settings.from_name.is_empty() {
        settings.from_name = "Marquee".to_string();
    }
    settings.reply_to = settings
        .reply_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if settings.port == 0 {
        return Err(CoreError::validation(
            "SMTP port must be between 1 and 65535",
            Some("port"),
        ));
    }

    if !settings.host.is_empty() {
        settings.host = validate_smtp_host(&settings.host)
            .map_err(|e| CoreError::validation(e.to_string(), Some("host")))?;
    }

    if !settings.from_address.is_empty() {
        settings.from_address = validate_email_address(&settings.from_address)
            .map_err(|e| CoreError::validation(e.to_string(), Some("from_address")))?;
    }

    if let Some(ref reply_to) = settings.reply_to {
        let valid = validate_email_address(reply_to)
            .map_err(|e| CoreError::validation(e.to_string(), Some("reply_to")))?;
        settings.reply_to = Some(valid);
    }

    if settings.enabled {
        if settings.host.is_empty() {
            return Err(CoreError::validation(
                "SMTP host is required when email is enabled",
                Some("host"),
            ));
        }
        if settings.from_address.is_empty() {
            return Err(CoreError::validation(
                "From email address is required when email is enabled",
                Some("from_address"),
            ));
        }
    }

    Ok(())
}

fn is_smtp_tls_weakened(prev: &EmailSettings, next: &EmailSettings) -> bool {
    (!prev.allow_insecure_tls && next.allow_insecure_tls)
        || (prev.encryption != SmtpEncryption::None && next.encryption == SmtpEncryption::None)
}

/// Checks whether changing SMTP `host`, `port`, or weakening TLS without supplying a new password
/// would expose stored credentials. Returns `true` when clearing `host` clears stored credentials.
pub(crate) fn check_email_secret_origin_binding(
    prev: &EmailSettings,
    next: &EmailSettings,
    secrets: &EmailSecrets,
    incoming_password_present: bool,
    incoming_username_present: bool,
) -> Result<(bool, bool), CoreError> {
    let has_stored_password = secrets
        .password
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    let host_changed = !prev.host.trim().eq_ignore_ascii_case(next.host.trim())
        || prev.port != next.port;
    let tls_weakened = is_smtp_tls_weakened(prev, next);
    if !incoming_password_present && has_stored_password && (host_changed || tls_weakened) {
        if next.host.is_empty() {
            return Ok((true, true));
        }
        return Err(CoreError::validation(
            "Changing SMTP host, port, or weakening TLS requires providing a new password or clearing it explicitly",
            Some("password"),
        ));
    }
    let clear_username = !incoming_username_present
        && (host_changed || tls_weakened)
        && secrets.username.is_some();
    Ok((false, clear_username))
}

/// Validates an optional SMTP password without trimming intentional leading/trailing spaces
/// (`""` signals explicit clearing).
fn validate_optional_smtp_password(raw: &SecretString) -> Result<Option<String>, CoreError> {
    let val = raw.expose_secret();
    if val.is_empty() {
        return Ok(None);
    }
    if val.len() > 1024 {
        return Err(CoreError::validation(
            "password must be at most 1024 characters",
            Some("password"),
        ));
    }
    if val.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "password must not contain control characters",
            Some("password"),
        ));
    }
    Ok(Some(val.to_string()))
}

fn resolve_test_email_config(
    saved_settings: EmailSettings,
    saved_secrets: EmailSecrets,
    overrides: Option<UpdateEmailSettingsInput>,
) -> Result<(EmailSettings, EmailSecrets), CoreError> {
    match overrides {
        Some(mut ov) => {
            // Force enabled=true for validation so missing host/from_address are caught clearly.
            ov.settings.enabled = true;
            validate_and_normalize_email_settings(&mut ov.settings)?;
            let same_endpoint = saved_settings
                .host
                .trim()
                .eq_ignore_ascii_case(ov.settings.host.trim())
                && saved_settings.port == ov.settings.port;
            let tls_weakened = is_smtp_tls_weakened(&saved_settings, &ov.settings);
            let can_reuse_saved_secrets = same_endpoint && !tls_weakened;
            let username = match ov.username {
                Some(ref u) => validate_optional_secret(u, "username", 1024)?,
                None if can_reuse_saved_secrets => saved_secrets.username.clone(),
                None => None,
            };
            let password = match ov.password {
                Some(ref p) => validate_optional_smtp_password(p)?,
                None if can_reuse_saved_secrets => saved_secrets.password.clone(),
                None => None,
            };
            Ok((ov.settings, EmailSecrets { username, password }))
        }
        None => {
            let mut s = saved_settings;
            s.enabled = true;
            validate_and_normalize_email_settings(&mut s)?;
            Ok((s, saved_secrets))
        }
    }
}

impl SettingsService {
    fn build_email_view(
        settings: EmailSettings,
        secrets: &EmailSecrets,
        public_url_configured: bool,
    ) -> EmailSettingsView {
        let is_configured = settings.enabled
            && !settings.host.trim().is_empty()
            && !settings.from_address.trim().is_empty();
        EmailSettingsView {
            settings,
            has_username: secrets
                .username
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
            has_password: secrets
                .password
                .as_deref()
                .is_some_and(|s| !s.is_empty()),
            public_url_configured,
            is_configured,
        }
    }

    /// Reads the raw non-sensitive `EmailSettings` from `ConfigStore`.
    pub async fn get_email_raw(&self) -> Result<EmailSettings, CoreError> {
        Ok(self
            .config
            .get_json::<EmailSettings>(CONFIG_KEY_EMAIL)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    /// Reads the decrypted `EmailSecrets` from `ConfigStore`.
    pub async fn get_email_secrets(&self) -> Result<EmailSecrets, CoreError> {
        Ok(self
            .config
            .get_json::<EmailSecrets>(CONFIG_KEY_EMAIL_SECRETS)
            .await?
            .map(|(_, v)| v)
            .unwrap_or_default())
    }

    /// Returns the redacted `EmailSettingsView` suitable for `/api/v1/settings/email`.
    pub async fn get_email(&self) -> Result<EmailSettingsView, CoreError> {
        let settings = self.get_email_raw().await?;
        let secrets = self.get_email_secrets().await?;
        let general = self.get_general().await?;
        let public_url_configured = !general.public_url.trim().is_empty();
        Ok(Self::build_email_view(
            settings,
            &secrets,
            public_url_configured,
        ))
    }

    /// Builds a ready-to-use `SmtpClient` from the currently stored email settings,
    /// returning `None` if email is disabled or incomplete.
    pub async fn build_smtp_client(&self) -> Result<Option<SmtpClient>, CoreError> {
        let settings = self.get_email_raw().await?;
        if !settings.enabled
            || settings.host.trim().is_empty()
            || settings.from_address.trim().is_empty()
        {
            return Ok(None);
        }
        let secrets = self.get_email_secrets().await?;
        Ok(Some(SmtpClient::new(
            SmtpConfig {
                host: settings.host,
                port: settings.port,
                encryption: settings.encryption,
                from_address: settings.from_address,
                from_name: settings.from_name,
                reply_to: settings.reply_to,
                allow_insecure_tls: settings.allow_insecure_tls,
            },
            SmtpSecrets {
                username: secrets.username.clone(),
                password: secrets.password.clone(),
            },
        )))
    }

    /// Validates and persists updated email settings and optional secret changes atomically.
    pub async fn update_email(
        &self,
        mut input: UpdateEmailSettingsInput,
    ) -> Result<EmailSettingsView, CoreError> {
        validate_and_normalize_email_settings(&mut input.settings)?;
        let incoming_user = input
            .username
            .as_ref()
            .map(|u| validate_optional_secret(u, "username", 1024))
            .transpose()?;
        let incoming_pass = input
            .password
            .as_ref()
            .map(validate_optional_smtp_password)
            .transpose()?;

        let config = self.config.clone();
        let next = input.settings.clone();
        let (secret_changed, final_secrets) = self
            .config
            .db()
            .write_tx_retry(|tx| {
                let config = config.clone();
                let next = next.clone();
                let incoming_user = incoming_user.clone();
                let incoming_pass = incoming_pass.clone();
                Box::pin(async move {
                    let lock_a = format!("setting:{CONFIG_KEY_EMAIL}");
                    let lock_b = format!("setting:{CONFIG_KEY_EMAIL_SECRETS}");
                    acquire_tx_advisory_locks(tx, &[&lock_a, &lock_b]).await?;
                    let prev: EmailSettings = config
                        .get_json_tx(tx, CONFIG_KEY_EMAIL)
                        .await?
                        .unwrap_or_default();
                    let mut secrets: EmailSecrets = config
                        .get_secret_json_tx(tx, CONFIG_KEY_EMAIL_SECRETS)
                        .await?
                        .unwrap_or_default();

                    let (clear_all, clear_username) = check_email_secret_origin_binding(
                        &prev,
                        &next,
                        &secrets,
                        incoming_pass.is_some(),
                        incoming_user.is_some(),
                    )?;
                    let mut secret_changed = false;
                    if clear_all {
                        secrets.username = None;
                        secrets.password = None;
                        secret_changed = true;
                    } else if clear_username {
                        secrets.username = None;
                        secret_changed = true;
                    }

                    if let Some(u) = incoming_user {
                        let clearing_user = u.is_none();
                        secrets.username = u;
                        // Clearing SMTP username without supplying a new password clears any
                        // orphaned password (consistent with TVDB key/pin clearing).
                        if clearing_user && incoming_pass.is_none() {
                            secrets.password = None;
                        }
                        secret_changed = true;
                    }
                    if let Some(p) = incoming_pass {
                        secrets.password = p;
                        secret_changed = true;
                    }

                    config
                        .upsert_json_tx(tx, CONFIG_KEY_EMAIL, &next, SCHEMA_VERSION)
                        .await?;
                    if secret_changed {
                        config
                            .upsert_secret_json_tx(
                                tx,
                                CONFIG_KEY_EMAIL_SECRETS,
                                &secrets,
                                SCHEMA_VERSION,
                            )
                            .await?;
                    }
                    Ok::<(bool, EmailSecrets), CoreError>((secret_changed, secrets))
                })
            })
            .await?;

        if secret_changed {
            self.config
                .invalidate_keys(&[CONFIG_KEY_EMAIL, CONFIG_KEY_EMAIL_SECRETS])
                .await;
        } else {
            self.config.invalidate_key(CONFIG_KEY_EMAIL).await;
        }

        let general = self.get_general().await?;
        let public_url_configured = !general.public_url.trim().is_empty();
        Ok(Self::build_email_view(
            input.settings,
            &final_secrets,
            public_url_configured,
        ))
    }

    /// Sends a test email to `recipient_email` using either the saved configuration or
    /// optional unsaved form overrides.
    pub async fn test_email(
        &self,
        recipient_email: &str,
        overrides: Option<UpdateEmailSettingsInput>,
    ) -> Result<EmailTestOutcome, CoreError> {
        let valid_recipient = validate_email_address(recipient_email)
            .map_err(|e| CoreError::validation(e.to_string(), Some("recipient_email")))?;

        let saved_settings = self.get_email_raw().await?;
        let saved_secrets = self.get_email_secrets().await?;
        let (effective_settings, effective_secrets) =
            resolve_test_email_config(saved_settings, saved_secrets, overrides)?;

        let general = self.get_general().await?;
        let rendered = render_test_email(&general.instance_name);
        let client = SmtpClient::new(
            SmtpConfig {
                host: effective_settings.host,
                port: effective_settings.port,
                encryption: effective_settings.encryption,
                from_address: effective_settings.from_address,
                from_name: effective_settings.from_name,
                reply_to: effective_settings.reply_to,
                allow_insecure_tls: effective_settings.allow_insecure_tls,
            },
            SmtpSecrets {
                username: effective_secrets.username.clone(),
                password: effective_secrets.password.clone(),
            },
        );

        let started = Instant::now();
        let res = client
            .send_email(&EmailMessage {
                to: vec![valid_recipient.clone()],
                subject: rendered.subject,
                text_body: rendered.text_body,
                html_body: Some(rendered.html_body),
            })
            .await;
        let latency_ms = started.elapsed().as_millis() as u64;

        match res {
            Ok(()) => Ok(EmailTestOutcome {
                ok: true,
                latency_ms,
                message: format!("Test email sent to {valid_recipient}"),
            }),
            Err(err) => Ok(EmailTestOutcome {
                ok: false,
                latency_ms,
                message: marquee_integrations::http::redact_secrets_in_text(&err.to_string()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_email_settings_allows_disabled_empty() {
        let mut s = EmailSettings::default();
        assert!(validate_and_normalize_email_settings(&mut s).is_ok());
    }

    #[test]
    fn validate_email_settings_requires_host_and_from_when_enabled() {
        let mut s = EmailSettings {
            enabled: true,
            ..Default::default()
        };
        assert!(validate_and_normalize_email_settings(&mut s).is_err());

        s.host = "smtp.example.com".to_string();
        assert!(validate_and_normalize_email_settings(&mut s).is_err());

        s.from_address = "noreply@example.com".to_string();
        assert!(validate_and_normalize_email_settings(&mut s).is_ok());
    }

    #[test]
    fn validate_email_settings_blocks_metadata_ip() {
        let mut s = EmailSettings {
            enabled: true,
            host: "169.254.169.254".to_string(),
            from_address: "noreply@example.com".to_string(),
            ..Default::default()
        };
        assert!(validate_and_normalize_email_settings(&mut s).is_err());
    }

    #[test]
    fn test_email_does_not_reuse_secrets_when_tls_weakened() {
        let saved = EmailSettings {
            enabled: true,
            host: "smtp.example.com".to_string(),
            port: 587,
            encryption: SmtpEncryption::StartTls,
            from_address: "noreply@example.com".to_string(),
            ..Default::default()
        };
        let secrets = EmailSecrets {
            username: Some("smtp-user".to_string()),
            password: Some("smtp-pass".to_string()),
        };

        // Same endpoint and same TLS strength reuses stored credentials.
        let (_, reused) = resolve_test_email_config(
            saved.clone(),
            secrets.clone(),
            Some(UpdateEmailSettingsInput {
                settings: saved.clone(),
                username: None,
                password: None,
            }),
        )
        .unwrap();
        assert_eq!(reused.username.as_deref(), Some("smtp-user"));
        assert_eq!(reused.password.as_deref(), Some("smtp-pass"));

        // Enabling allow_insecure_tls must NOT reuse stored credentials.
        let mut insecure = saved.clone();
        insecure.allow_insecure_tls = true;
        let (_, stripped_insecure) = resolve_test_email_config(
            saved.clone(),
            secrets.clone(),
            Some(UpdateEmailSettingsInput {
                settings: insecure,
                username: None,
                password: None,
            }),
        )
        .unwrap();
        assert!(stripped_insecure.username.is_none());
        assert!(stripped_insecure.password.is_none());

        // Downgrading encryption StartTls -> None must NOT reuse stored credentials.
        let mut plaintext = saved.clone();
        plaintext.encryption = SmtpEncryption::None;
        let (_, stripped_plain) = resolve_test_email_config(
            saved,
            secrets,
            Some(UpdateEmailSettingsInput {
                settings: plaintext,
                username: None,
                password: None,
            }),
        )
        .unwrap();
        assert!(stripped_plain.username.is_none());
        assert!(stripped_plain.password.is_none());
    }

    #[tokio::test]
    async fn update_email_rejects_tls_weakening_without_password_reentry() {
        use std::sync::Arc;
        use marquee_db::DbPools;
        use marquee_integrations::http::HttpClientFactory;
        use secrecy::SecretString;
        use tempfile::TempDir;
        use crate::config_store::ConfigStore;
        use crate::crypto::SecretKey;

        let dir = TempDir::new().unwrap();
        let url = marquee_db::pools::sqlite_url_for_path(&dir.path().join("email_tls.sqlite"));
        let db = DbPools::connect_and_migrate(&url).await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let config = ConfigStore::new(db, key);
        let svc = SettingsService::new(config, HttpClientFactory::new_default());

        let base = EmailSettings {
            enabled: true,
            host: "smtp.example.com".to_string(),
            port: 587,
            encryption: SmtpEncryption::StartTls,
            from_address: "noreply@example.com".to_string(),
            ..Default::default()
        };

        let saved = svc
            .update_email(UpdateEmailSettingsInput {
                settings: base.clone(),
                username: Some(SecretString::from("user".to_string())),
                password: Some(SecretString::from("secret-pass".to_string())),
            })
            .await
            .unwrap();
        assert!(saved.has_password);

        // Weakening allow_insecure_tls: false -> true with password=None must fail.
        let mut insecure = base.clone();
        insecure.allow_insecure_tls = true;
        assert!(
            svc.update_email(UpdateEmailSettingsInput {
                settings: insecure.clone(),
                username: None,
                password: None,
            })
            .await
            .is_err()
        );

        // Downgrading StartTls -> None with password=None must fail.
        let mut plaintext = base.clone();
        plaintext.encryption = SmtpEncryption::None;
        assert!(
            svc.update_email(UpdateEmailSettingsInput {
                settings: plaintext.clone(),
                username: None,
                password: None,
            })
            .await
            .is_err()
        );

        // Explicitly re-entering password succeeds.
        let updated = svc
            .update_email(UpdateEmailSettingsInput {
                settings: insecure,
                username: None,
                password: Some(SecretString::from("new-pass".to_string())),
            })
            .await
            .unwrap();
        assert!(updated.settings.allow_insecure_tls);
        assert!(updated.has_password);

        // Explicitly clearing password on StartTls -> None succeeds.
        let cleared = svc
            .update_email(UpdateEmailSettingsInput {
                settings: plaintext,
                username: None,
                password: Some(SecretString::from(String::new())),
            })
            .await
            .unwrap();
        assert_eq!(cleared.settings.encryption, SmtpEncryption::None);
        assert!(!cleared.has_password);
        assert!(!cleared.has_username);

        // Clearing username without supplying a new password also clears any orphaned password.
        let re_saved = svc
            .update_email(UpdateEmailSettingsInput {
                settings: base.clone(),
                username: Some(SecretString::from("user2".to_string())),
                password: Some(SecretString::from("pass2".to_string())),
            })
            .await
            .unwrap();
        assert!(re_saved.has_username && re_saved.has_password);
        let cleared_user = svc
            .update_email(UpdateEmailSettingsInput {
                settings: base,
                username: Some(SecretString::from(String::new())),
                password: None,
            })
            .await
            .unwrap();
        assert!(!cleared_user.has_username);
        assert!(!cleared_user.has_password);
    }
}
