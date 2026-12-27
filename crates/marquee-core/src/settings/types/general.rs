//! General instance and reverse-proxy settings schema.
//!
//! Owns `GeneralSettings` and its serde defaults.
//! Does *not* own validation or persistence (`settings::general`).

use serde::{Deserialize, Serialize};

use super::default_instance_name;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeneralSettings {
    #[serde(default = "default_instance_name")]
    pub instance_name: String,
    #[serde(default)]
    pub public_url: String,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    #[serde(default)]
    pub frame_ancestors: String,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
    #[serde(default)]
    pub analytics_enabled: bool,
    #[serde(default = "default_update_branch")]
    pub update_branch: String,
}

fn default_timezone() -> String {
    "UTC".to_string()
}
fn default_language() -> String {
    "en".to_string()
}
fn default_log_level() -> String {
    "info".to_string()
}
fn default_update_branch() -> String {
    option_env!("MARQUEE_BUILD_GIT_BRANCH")
        .filter(|b| !b.is_empty())
        .unwrap_or("main")
        .to_string()
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            instance_name: default_instance_name(),
            public_url: String::new(),
            trusted_proxies: Vec::new(),
            frame_ancestors: String::new(),
            timezone: default_timezone(),
            language: default_language(),
            log_level: default_log_level(),
            analytics_enabled: false,
            update_branch: default_update_branch(),
        }
    }
}
