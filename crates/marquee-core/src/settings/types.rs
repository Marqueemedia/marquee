//! Typed settings schemas, encrypted secret structs, and update inputs for `settings`.
//!
//! Owns `GeneralSettings`, `AuthSettings`/`AuthSecrets`, `AutomationSettings`/`AutomationSecrets`,
//! `MetadataSettings`/`MetadataSecrets`, and provider configs (`OidcPublicConfig`, `PlexAuthConfig`,
//! `JellyfinAuthConfig`, `ForwardAuthConfig`). Does *not* own persistence (`settings::mod` / `ConfigStore`).
//! Invariants: secret structs derive `Zeroize` + `#[zeroize(drop)]`; view types expose only
//! `has_*` booleans and never return plaintext secrets.

use std::collections::BTreeMap;

use marquee_domain::PropersRepacksPolicy;
use marquee_integrations::SmtpEncryption;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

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

fn default_instance_name() -> String {
    "Marquee".to_string()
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

fn default_true() -> bool {
    true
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
    #[serde(default)]
    pub propers_repacks_policy: PropersRepacksPolicy,
    #[serde(default = "default_protocol_preference")]
    pub protocol_preference: String,
    #[serde(default = "default_true")]
    pub broadcast_pre_air_guard_enabled: bool,
    #[serde(default = "default_true")]
    pub warn_on_copy_fallback: bool,
    #[serde(default)]
    pub cross_seed_webhook_url: Option<String>,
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
    1000
}
fn default_seadex_best() -> i32 {
    2000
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
            protocol_preference: default_protocol_preference(),
            propers_repacks_policy: PropersRepacksPolicy::default(),
            broadcast_pre_air_guard_enabled: true,
            warn_on_copy_fallback: true,
            cross_seed_webhook_url: None,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MetadataSettings {
    #[serde(default = "default_true")]
    pub use_marquee_relay: bool,
    #[serde(default = "default_meta_lang")]
    pub language: String,
    #[serde(default = "default_meta_region")]
    pub region: String,
    #[serde(default)]
    pub include_adult: bool,
    #[serde(default = "default_true")]
    pub prefer_english_titles: bool,
    #[serde(default = "default_episode_ordering")]
    pub default_episode_ordering: String,
    #[serde(default = "default_true")]
    pub anime_mapping_sync_enabled: bool,
    #[serde(default)]
    pub imdb_ratings_sync_enabled: bool,
    #[serde(default = "default_true")]
    pub tvmaze_enabled: bool,
    #[serde(default)]
    pub tmdb_base_url: String,
    #[serde(default)]
    pub tvdb_base_url: String,
    #[serde(default)]
    pub mdblist_base_url: String,
    #[serde(default)]
    pub mdblist_ratings_sync_enabled: bool,
    #[serde(default = "default_mdblist_daily_budget")]
    pub mdblist_daily_request_budget: i32,
    #[serde(default = "default_mdblist_ratings_ttl_days")]
    pub mdblist_ratings_ttl_days: i32,
    #[serde(default)]
    pub trakt_base_url: String,
    #[serde(default)]
    pub trakt_client_id: String,
    #[serde(default = "default_true")]
    pub artwork_cache_enabled: bool,
    #[serde(default = "default_true")]
    pub artwork_cache_season_posters: bool,
    #[serde(default)]
    pub artwork_cache_max_mb: u64,
}

fn default_meta_lang() -> String {
    "en-US".to_string()
}
fn default_meta_region() -> String {
    "US".to_string()
}
fn default_episode_ordering() -> String {
    "tmdb_aired".to_string()
}
fn default_mdblist_daily_budget() -> i32 {
    500
}
fn default_mdblist_ratings_ttl_days() -> i32 {
    14
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            use_marquee_relay: true,
            language: default_meta_lang(),
            region: default_meta_region(),
            include_adult: false,
            prefer_english_titles: true,
            default_episode_ordering: default_episode_ordering(),
            anime_mapping_sync_enabled: true,
            imdb_ratings_sync_enabled: false,
            tvmaze_enabled: true,
            tmdb_base_url: String::new(),
            tvdb_base_url: String::new(),
            mdblist_base_url: String::new(),
            mdblist_ratings_sync_enabled: false,
            mdblist_daily_request_budget: default_mdblist_daily_budget(),
            mdblist_ratings_ttl_days: default_mdblist_ratings_ttl_days(),
            trakt_base_url: String::new(),
            trakt_client_id: String::new(),
            artwork_cache_enabled: true,
            artwork_cache_season_posters: true,
            artwork_cache_max_mb: 0,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Zeroize)]
#[zeroize(drop)]
pub struct MetadataSecrets {
    #[serde(default)]
    pub tmdb_api_key: Option<String>,
    #[serde(default)]
    pub tvdb_api_key: Option<String>,
    #[serde(default)]
    pub tvdb_pin: Option<String>,
    #[serde(default)]
    pub mdblist_api_key: Option<String>,
    #[serde(default)]
    pub trakt_client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataSettingsView {
    #[serde(flatten)]
    pub settings: MetadataSettings,
    pub has_tmdb_api_key: bool,
    pub has_tvdb_api_key: bool,
    pub has_tvdb_pin: bool,
    pub has_mdblist_api_key: bool,
    pub has_trakt_client_secret: bool,
    #[serde(default)]
    pub relay_available: bool,
    #[serde(default)]
    pub tmdb_mode: String,
    #[serde(default)]
    pub tvdb_mode: String,
}

#[derive(Clone, Default, Deserialize)]
pub struct UpdateMetadataSettingsInput {
    #[serde(flatten)]
    pub settings: MetadataSettings,
    /// `None` preserves existing key; `Some("")` clears it.
    pub tmdb_api_key: Option<SecretString>,
    pub tvdb_api_key: Option<SecretString>,
    pub tvdb_pin: Option<SecretString>,
    pub mdblist_api_key: Option<SecretString>,
    #[serde(default)]
    pub trakt_client_secret: Option<SecretString>,
}

impl std::fmt::Debug for UpdateMetadataSettingsInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateMetadataSettingsInput")
            .field("settings", &self.settings)
            .field("tmdb_api_key", &self.tmdb_api_key.as_ref().map(|_| "[REDACTED]"))
            .field("tvdb_api_key", &self.tvdb_api_key.as_ref().map(|_| "[REDACTED]"))
            .field("tvdb_pin", &self.tvdb_pin.as_ref().map(|_| "[REDACTED]"))
            .field(
                "mdblist_api_key",
                &self.mdblist_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "trakt_client_secret",
                &self.trakt_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TvMazeTestOutcome {
    pub ok: bool,
    pub latency_ms: u64,
}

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
