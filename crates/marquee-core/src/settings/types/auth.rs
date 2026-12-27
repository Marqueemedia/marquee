//! Authentication provider settings schemas, secrets, and update inputs.
//!
//! Owns `AuthSettings`, `AuthSecrets`, `AuthSettingsView`, `UpdateAuthSettingsInput`, and
//! provider config structs (`OidcPublicConfig`, `PlexAuthConfig`, `JellyfinAuthConfig`,
//! `ForwardAuthConfig`). Does *not* own validation or persistence (`settings::auth`).
//! Invariants: `AuthSecrets` derives `Zeroize` + `#[zeroize(drop)]`; `Debug` on update inputs
//! redacts `oidc_client_secret`.

use std::collections::BTreeMap;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use super::default_true;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OidcPublicConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default = "default_oidc_scopes")]
    pub scopes: String,
    #[serde(default = "default_group_claim")]
    pub group_claim: String,
    #[serde(default)]
    pub group_role_map: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role")]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

fn default_oidc_scopes() -> String {
    "openid profile email".to_string()
}
fn default_group_claim() -> String {
    "groups".to_string()
}
fn default_auto_role() -> String {
    "User".to_string()
}

impl Default for OidcPublicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            display_name: "SSO".to_string(),
            issuer_url: String::new(),
            client_id: String::new(),
            scopes: default_oidc_scopes(),
            group_claim: default_group_claim(),
            group_role_map: BTreeMap::new(),
            auto_provision: false,
            default_role: default_auto_role(),
            allow_insecure_tls: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlexAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role")]
    pub default_role: String,
    #[serde(default = "default_true")]
    pub require_server_access: bool,
    #[serde(default)]
    pub allowed_machine_ids: Vec<String>,
}

impl Default for PlexAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_provision: false,
            default_role: default_auto_role(),
            require_server_access: true,
            allowed_machine_ids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JellyfinAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_jellyfin_server_type")]
    pub server_type: String,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role")]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

fn default_jellyfin_server_type() -> String {
    "jellyfin".to_string()
}

impl Default for JellyfinAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            server_type: default_jellyfin_server_type(),
            server_url: String::new(),
            auto_provision: false,
            default_role: default_auto_role(),
            allow_insecure_tls: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForwardAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_forward_auth_preset")]
    pub preset: String,
    #[serde(default = "default_user_header")]
    pub user_header: String,
    #[serde(default = "default_email_header")]
    pub email_header: String,
    #[serde(default = "default_groups_header")]
    pub groups_header: String,
    #[serde(default = "default_group_delimiter")]
    pub group_delimiter: String,
    #[serde(default)]
    pub group_role_map: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role")]
    pub default_role: String,
}

fn default_forward_auth_preset() -> String {
    "custom".to_string()
}
fn default_user_header() -> String {
    "Remote-User".to_string()
}
fn default_email_header() -> String {
    "Remote-Email".to_string()
}
fn default_groups_header() -> String {
    "Remote-Groups".to_string()
}
fn default_group_delimiter() -> String {
    ",".to_string()
}

impl ForwardAuthConfig {
    /// Returns `(user_header, email_header, groups_header, group_delimiter)` honoring
    /// well-known proxy presets when `preset != "custom"`.
    pub fn effective_headers(&self) -> (&str, &str, &str, &str) {
        match self.preset.trim().to_ascii_lowercase().as_str() {
            "authelia" | "pangolin" => ("Remote-User", "Remote-Email", "Remote-Groups", ","),
            "authentik" => (
                "X-authentik-username",
                "X-authentik-email",
                "X-authentik-groups",
                "|",
            ),
            "tailscale" => ("Tailscale-User-Login", "Tailscale-User-Login", "", ","),
            "cloudflare" => (
                "Cf-Access-Authenticated-User-Email",
                "Cf-Access-Authenticated-User-Email",
                "",
                ",",
            ),
            _ => (
                self.user_header.as_str(),
                self.email_header.as_str(),
                self.groups_header.as_str(),
                if self.group_delimiter.is_empty() {
                    ","
                } else {
                    self.group_delimiter.as_str()
                },
            ),
        }
    }
}

impl Default for ForwardAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: default_forward_auth_preset(),
            user_header: default_user_header(),
            email_header: default_email_header(),
            groups_header: default_groups_header(),
            group_delimiter: default_group_delimiter(),
            group_role_map: BTreeMap::new(),
            auto_provision: false,
            default_role: default_auto_role(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthSettings {
    #[serde(default = "default_true")]
    pub local_auth_enabled: bool,
    #[serde(default = "default_session_days")]
    pub session_lifetime_days: i64,
    #[serde(default)]
    pub oidc: OidcPublicConfig,
    #[serde(default)]
    pub plex: PlexAuthConfig,
    #[serde(default)]
    pub jellyfin: JellyfinAuthConfig,
    #[serde(default)]
    pub forward_auth: ForwardAuthConfig,
}

fn default_session_days() -> i64 {
    30
}

impl Default for AuthSettings {
    fn default() -> Self {
        Self {
            local_auth_enabled: true,
            session_lifetime_days: default_session_days(),
            oidc: OidcPublicConfig::default(),
            plex: PlexAuthConfig::default(),
            jellyfin: JellyfinAuthConfig::default(),
            forward_auth: ForwardAuthConfig::default(),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct AuthSecrets {
    #[serde(default)]
    pub oidc_client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthSettingsView {
    #[serde(flatten)]
    pub settings: AuthSettings,
    pub has_oidc_client_secret: bool,
}

#[derive(Clone, Deserialize)]
pub struct UpdateAuthSettingsInput {
    #[serde(flatten)]
    pub settings: AuthSettings,
    /// `None` preserves existing secret; `Some("")` clears it.
    pub oidc_client_secret: Option<SecretString>,
}

impl std::fmt::Debug for UpdateAuthSettingsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateAuthSettingsInput")
            .field("settings", &self.settings)
            .field(
                "oidc_client_secret",
                &self.oidc_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}
