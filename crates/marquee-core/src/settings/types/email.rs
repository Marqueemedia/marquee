//! SMTP email settings schemas, secrets, and update inputs.
//!
//! Owns `EmailSettings`, `EmailSecrets`, `EmailSettingsView`, `UpdateEmailSettingsInput`, and
//! `EmailTestOutcome`. Does *not* own validation or persistence (`settings::email`).
//! Invariants: `EmailSecrets` derives `Zeroize` + `#[zeroize(drop)]`; `Debug` on secrets and
//! update inputs redacts SMTP `username` and `password`.

use marquee_integrations::SmtpEncryption;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use super::default_instance_name;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmailSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub encryption: SmtpEncryption,
    #[serde(default)]
    pub from_address: String,
    #[serde(default = "default_instance_name")]
    pub from_name: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

fn default_smtp_port() -> u16 {
    587
}

impl Default for EmailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: default_smtp_port(),
            encryption: SmtpEncryption::StartTls,
            from_address: String::new(),
            from_name: default_instance_name(),
            reply_to: None,
            allow_insecure_tls: false,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct EmailSecrets {
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

impl std::fmt::Debug for EmailSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailSecrets")
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailSettingsView {
    #[serde(flatten)]
    pub settings: EmailSettings,
    pub has_username: bool,
    pub has_password: bool,
    pub public_url_configured: bool,
    pub is_configured: bool,
}

#[derive(Clone, Default, Deserialize)]
pub struct UpdateEmailSettingsInput {
    #[serde(flatten)]
    pub settings: EmailSettings,
    /// `None` preserves existing username; `Some("")` clears it.
    #[serde(default)]
    pub username: Option<SecretString>,
    /// `None` preserves existing password; `Some("")` clears it.
    #[serde(default)]
    pub password: Option<SecretString>,
}

impl std::fmt::Debug for UpdateEmailSettingsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateEmailSettingsInput")
            .field("settings", &self.settings)
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
    pub message: String,
}
