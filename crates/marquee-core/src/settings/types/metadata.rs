//! Metadata provider settings schemas, secrets, and update inputs.
//!
//! Owns `MetadataSettings`, `MetadataSecrets`, `MetadataSettingsView`,
//! `UpdateMetadataSettingsInput`, and `TvMazeTestOutcome`.
//! Does *not* own validation or persistence (`settings::metadata`).
//! Invariants: `MetadataSecrets` derives `Zeroize` + `#[zeroize(drop)]`; `Debug` on update
//! inputs redacts all API keys, PINs, and client secrets.

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use super::default_true;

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
