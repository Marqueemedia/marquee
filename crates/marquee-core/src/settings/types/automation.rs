//! Automation and Cross-Seed settings schemas, secrets, and update inputs.
//!
//! Owns `AutomationSettings`, `AutomationSecrets`, `AutomationSettingsView`, and
//! `UpdateAutomationSettingsInput`. Does *not* own validation or persistence
//! (`settings::automation`).
//! Invariants: `AutomationSecrets` derives `Zeroize` + `#[zeroize(drop)]`; `Debug` on update
//! inputs redacts `cross_seed_api_key`.

use marquee_domain::PropersRepacksPolicy;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use super::default_true;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AutomationSettings {
    #[serde(default = "default_rss_mins")]
    pub rss_sync_interval_minutes: i32,
    #[serde(default = "default_sweep_mins")]
    pub missing_upgrade_sweep_interval_minutes: i32,
    #[serde(default = "default_cdh_secs")]
    pub cdh_interval_seconds: i32,
    #[serde(default = "default_max_downloads")]
    pub max_concurrent_downloads: i32,
    #[serde(default = "default_true")]
    pub auto_search_on_add: bool,
    #[serde(default = "default_true")]
    pub auto_blocklist_on_failure: bool,
    #[serde(default = "default_true")]
    pub seadex_enabled: bool,
    #[serde(default = "default_seadex_preferred")]
    pub seadex_preferred_bonus: i32,
    #[serde(default = "default_seadex_best")]
    pub seadex_best_bonus: i32,
    #[serde(default = "default_true")]
    pub bad_groups_enabled: bool,
    #[serde(default)]
    pub stalled_cleanup_enabled: bool,
    #[serde(default = "default_max_stalled_mins")]
    pub max_stalled_mins: i32,
    #[serde(default = "default_max_metadata_mins")]
    pub max_metadata_mins: i32,
    /// Minimum download speed floor in KB/s (`0` = disabled, stalled 0 B/s only).
    #[serde(default)]
    pub min_download_speed_kbps: i32,
    /// Maximum acceptable ETA in hours (`0` = disabled).
    #[serde(default)]
    pub max_download_eta_hours: i32,
    /// Do not auto-evict stalled/slow downloads at or above this progress percentage (`0..=100`;
    /// `100` disables the ceiling). Protects private-tracker H&R standing and nearly-complete files.
    #[serde(default = "default_stalled_max_progress_pct")]
    pub stalled_max_progress_pct: i32,
    #[serde(default = "default_sweep_batch_size")]
    pub sweep_batch_size: i32,
    #[serde(default = "default_sweep_cooldown_hours")]
    pub sweep_cooldown_hours: i32,
    #[serde(default = "default_max_auto_grabs_per_hour")]
    pub max_auto_grabs_per_hour: i32,
    #[serde(default)]
    pub default_seed_ratio_limit: Option<f64>,
    #[serde(default)]
    pub default_seed_time_limit_mins: Option<i32>,
    #[serde(default = "default_true")]
    pub reap_dead_tracker_seeds: bool,
    #[serde(default = "default_dead_tracker_grace_mins")]
    pub dead_tracker_grace_mins: i32,
    #[serde(default)]
    pub orphan_scan_roots: Vec<String>,
    #[serde(default = "default_min_orphan_age_hours")]
    pub min_orphan_age_hours: i32,
    #[serde(default = "default_orphan_health_threshold_gb")]
    pub orphan_health_threshold_gb: i32,
    #[serde(default)]
    pub propers_repacks_policy: PropersRepacksPolicy,
    #[serde(default = "default_protocol_preference")]
    pub protocol_preference: String,
    #[serde(default = "default_true")]
    pub broadcast_pre_air_guard_enabled: bool,
    #[serde(default = "default_true")]
    pub warn_on_copy_fallback: bool,
    /// Opt-in sequel warm-up: when incremental watch sync records a user completing movie N or
    /// season N's finale, automatically monitor/request installment N+1 (default `false`).
    #[serde(default)]
    pub sequel_warmup_enabled: bool,
    #[serde(default)]
    pub cross_seed_webhook_url: Option<String>,
    #[serde(default)]
    pub cross_seed_allow_insecure_tls: bool,
}

fn default_rss_mins() -> i32 {
    15
}
fn default_sweep_mins() -> i32 {
    60
}
fn default_cdh_secs() -> i32 {
    60
}
fn default_max_downloads() -> i32 {
    0
}
fn default_seadex_preferred() -> i32 {
    1500
}
fn default_seadex_best() -> i32 {
    3000
}
fn default_max_stalled_mins() -> i32 {
    180
}
fn default_max_metadata_mins() -> i32 {
    60
}
fn default_stalled_max_progress_pct() -> i32 {
    95
}
fn default_sweep_batch_size() -> i32 {
    25
}
fn default_sweep_cooldown_hours() -> i32 {
    24
}
fn default_max_auto_grabs_per_hour() -> i32 {
    10
}
fn default_dead_tracker_grace_mins() -> i32 {
    30
}
fn default_min_orphan_age_hours() -> i32 {
    48
}
fn default_orphan_health_threshold_gb() -> i32 {
    50
}
fn default_protocol_preference() -> String {
    "none".to_string()
}

impl Default for AutomationSettings {
    fn default() -> Self {
        Self {
            rss_sync_interval_minutes: default_rss_mins(),
            missing_upgrade_sweep_interval_minutes: default_sweep_mins(),
            cdh_interval_seconds: default_cdh_secs(),
            max_concurrent_downloads: default_max_downloads(),
            auto_search_on_add: true,
            auto_blocklist_on_failure: true,
            seadex_enabled: true,
            seadex_preferred_bonus: default_seadex_preferred(),
            seadex_best_bonus: default_seadex_best(),
            bad_groups_enabled: true,
            stalled_cleanup_enabled: false,
            max_stalled_mins: default_max_stalled_mins(),
            max_metadata_mins: default_max_metadata_mins(),
            min_download_speed_kbps: 0,
            max_download_eta_hours: 0,
            stalled_max_progress_pct: default_stalled_max_progress_pct(),
            sweep_batch_size: default_sweep_batch_size(),
            sweep_cooldown_hours: default_sweep_cooldown_hours(),
            max_auto_grabs_per_hour: default_max_auto_grabs_per_hour(),
            default_seed_ratio_limit: None,
            default_seed_time_limit_mins: None,
            reap_dead_tracker_seeds: true,
            dead_tracker_grace_mins: default_dead_tracker_grace_mins(),
            orphan_scan_roots: Vec::new(),
            min_orphan_age_hours: default_min_orphan_age_hours(),
            orphan_health_threshold_gb: default_orphan_health_threshold_gb(),
            protocol_preference: default_protocol_preference(),
            propers_repacks_policy: PropersRepacksPolicy::default(),
            broadcast_pre_air_guard_enabled: true,
            warn_on_copy_fallback: true,
            sequel_warmup_enabled: false,
            cross_seed_webhook_url: None,
            cross_seed_allow_insecure_tls: false,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct AutomationSecrets {
    #[serde(default)]
    pub cross_seed_api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationSettingsView {
    #[serde(flatten)]
    pub settings: AutomationSettings,
    pub has_cross_seed_api_key: bool,
}

#[derive(Clone, Deserialize)]
pub struct UpdateAutomationSettingsInput {
    #[serde(flatten)]
    pub settings: AutomationSettings,
    /// `None` preserves existing secret; `Some("")` clears it.
    pub cross_seed_api_key: Option<SecretString>,
}

impl std::fmt::Debug for UpdateAutomationSettingsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateAutomationSettingsInput")
            .field("settings", &self.settings)
            .field(
                "cross_seed_api_key",
                &self.cross_seed_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}
