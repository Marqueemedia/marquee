//! Mobile companion push settings schemas and redacted view DTOs.
//!
//! Owns [`MobileSettings`], [`MobileSettingsView`], and [`MAX_UNIFIED_PUSH_ALLOWED_ORIGINS`].
//! Does *not* own validation, persistence (`settings::mobile`), or runtime delivery
//! (`crate::mobile_push`).
//! Invariants: never exposes push relay bearer tokens; `include_mobile_deep_links` defaults to
//! `false` so existing notification channel URLs are never unexpectedly altered.

use serde::{Deserialize, Serialize};

use super::default_true;

/// Maximum number of admin-allowlisted LAN/Tailscale UnifiedPush origins.
pub const MAX_UNIFIED_PUSH_ALLOWED_ORIGINS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MobileSettings {
    #[serde(default = "default_true")]
    pub push_relay_enabled: bool,
    #[serde(default)]
    pub unified_push_allowed_origins: Vec<String>,
    #[serde(default)]
    pub include_mobile_deep_links: bool,
}

impl Default for MobileSettings {
    fn default() -> Self {
        Self {
            push_relay_enabled: true,
            unified_push_allowed_origins: Vec::new(),
            include_mobile_deep_links: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MobileSettingsView {
    pub push_relay_enabled: bool,
    pub unified_push_allowed_origins: Vec<String>,
    pub include_mobile_deep_links: bool,
    pub relay_url_configured: bool,
    pub relay_effective_enabled: bool,
    pub relay_auth_configured: bool,
}
