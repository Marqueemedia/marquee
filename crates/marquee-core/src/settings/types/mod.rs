//! Shared re-exports for domain-scoped settings schemas, secret structs, and update inputs.
//!
//! Owns `pub use` re-exports from `general`, `auth`, `automation`, `metadata`, `email`, and `mobile`.
//! Does *not* own validation or persistence (`settings::mod` / `ConfigStore`).
//! Invariants: secret structs derive `Zeroize` + `#[zeroize(drop)]`; view types expose only
//! `has_*` booleans and never return plaintext secrets.

mod auth;
mod automation;
mod email;
mod general;
mod metadata;
mod mobile;

pub use auth::{
    AuthSecrets, AuthSettings, AuthSettingsView, ForwardAuthConfig, JellyfinAuthConfig,
    OidcPublicConfig, PlexAuthConfig, UpdateAuthSettingsInput,
};
pub use automation::{
    AutomationSecrets, AutomationSettings, AutomationSettingsView, UpdateAutomationSettingsInput,
};
pub use email::{
    EmailSecrets, EmailSettings, EmailSettingsView, EmailTestOutcome, UpdateEmailSettingsInput,
};
pub use general::GeneralSettings;
pub use metadata::{
    MetadataSecrets, MetadataSettings, MetadataSettingsView, TvMazeTestOutcome,
    UpdateMetadataSettingsInput,
};
pub use mobile::{MAX_UNIFIED_PUSH_ALLOWED_ORIGINS, MobileSettings, MobileSettingsView};

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn default_instance_name() -> String {
    "Marquee".to_string()
}
