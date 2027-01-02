//! Wire DTOs and snapshot models for live Sonarr (v3/v4) and Radarr (v3/v4/v5) API migration.
//!
//! Owns deserializable `/api/v3/*` response shapes, flexible v3-vs-v4/v5 serde adapters
//! (`ArrSpecFields`, `ArrIndexerFlags`, `deserialize_string_or_vec`, `deserialize_opt_int_or_string`),
//! and aggregate `ArrInspectSnapshot` / `ArrCoreSnapshot` outputs. Does *not* own HTTP requests
//! (`arr_import::mod`) or pure domain mapping (`arr_import::mapping`).
//! Invariant: uses `deserialize_null_default` on optional arrays so null JSON fields never fail.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::http::deserialize_null_default;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrSourceKind {
    Radarr,
    Sonarr,
}

impl ArrSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Radarr => "radarr",
            Self::Sonarr => "sonarr",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Radarr => "Radarr",
            Self::Sonarr => "Sonarr",
        }
    }

    pub const fn is_sonarr(self) -> bool {
        matches!(self, Self::Sonarr)
    }

    pub fn from_app_name(app_name: &str) -> Option<Self> {
        let lower = app_name.trim().to_ascii_lowercase();
        if lower.contains("radarr") {
            Some(Self::Radarr)
        } else if lower.contains("sonarr") {
            Some(Self::Sonarr)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrSystemStatus {
    pub app_name: String,
    pub instance_name: Option<String>,
    pub version: String,
    pub branch: Option<String>,
    pub os_name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrRootFolder {
    pub id: i64,
    pub path: String,
    pub free_space: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrTag {
    pub id: i32,
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrQualityRef {
    pub id: i32,
    pub name: String,
    pub source: Option<String>,
    pub resolution: Option<i32>,
    pub modifier: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrQualityDefinition {
    pub id: i64,
    pub quality: ArrQualityRef,
    pub title: String,
    pub min_size: Option<f64>,
    pub max_size: Option<f64>,
    pub preferred_size: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrFieldEntry {
    pub name: String,
    pub value: Value,
}

/// Live `*arr` APIs return `fields` as an array of `{ name, value }` objects, whereas normalized
/// or TRaSH JSON payloads represent `fields` as a plain JSON object map.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ArrSpecFields {
    Entries(Vec<ArrFieldEntry>),
    Map(Map<String, Value>),
    #[default]
    Null,
}

impl ArrSpecFields {
    pub fn into_map(&self) -> Map<String, Value> {
        match self {
            Self::Entries(entries) => entries
                .iter()
                .map(|e| (e.name.clone(), e.value.clone()))
                .collect(),
            Self::Map(map) => map.clone(),
            Self::Null => Map::new(),
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get_value(key).and_then(Value::as_str)
    }

    pub fn get_value(&self, key: &str) -> Option<&Value> {
        match self {
            Self::Entries(entries) => entries
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(key))
                .map(|e| &e.value),
            Self::Map(map) => map
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Self::Null => None,
        }
    }

    pub fn get_str_any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter()
            .find_map(|k| self.get_str(k).map(str::trim).filter(|s| !s.is_empty()))
    }

    pub fn get_i64_any(&self, keys: &[&str]) -> Option<i64> {
        keys.iter().find_map(|k| {
            let v = self.get_value(k)?;
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
    }

    pub fn get_f64_any(&self, keys: &[&str]) -> Option<f64> {
        keys.iter().find_map(|k| {
            let v = self.get_value(k)?;
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
                .filter(|x| x.is_finite())
        })
    }

    pub fn get_bool_any(&self, keys: &[&str]) -> Option<bool> {
        keys.iter().find_map(|k| {
            let v = self.get_value(k)?;
            v.as_bool().or_else(|| {
                v.as_str().and_then(|s| match s.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" => Some(true),
                    "false" | "0" => Some(false),
                    _ => None,
                })
            })
        })
    }

    pub fn get_i32_vec_any(&self, keys: &[&str]) -> Vec<i32> {
        for k in keys {
            if let Some(Value::Array(items)) = self.get_value(k) {
                let vals: Vec<i32> = items
                    .iter()
                    .filter_map(|v| {
                        v.as_i64()
                            .and_then(|i| i32::try_from(i).ok())
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
                    })
                    .collect();
                if !vals.is_empty() {
                    return vals;
                }
            }
        }
        Vec::new()
    }

    pub fn get_str_vec_any(&self, keys: &[&str]) -> Vec<String> {
        for k in keys {
            match self.get_value(k) {
                Some(Value::Array(items)) => {
                    let vals: Vec<String> = items
                        .iter()
                        .filter_map(|v| {
                            v.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        })
                        .collect();
                    if !vals.is_empty() {
                        return vals;
                    }
                }
                Some(Value::String(s)) => {
                    let vals: Vec<String> = s
                        .split([',', '\n'])
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                        .map(str::to_string)
                        .collect();
                    if !vals.is_empty() {
                        return vals;
                    }
                }
                _ => {}
            }
        }
        Vec::new()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrCfSpecification {
    pub name: String,
    pub implementation: String,
    pub negate: bool,
    pub required: bool,
    pub fields: ArrSpecFields,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrCustomFormat {
    pub id: i32,
    pub name: String,
    pub include_custom_format_when_renaming: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub specifications: Vec<ArrCfSpecification>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrLanguageRef {
    pub id: i32,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrQualityProfileItem {
    pub id: Option<i32>,
    pub name: Option<String>,
    pub quality: Option<ArrQualityRef>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub items: Vec<ArrQualityProfileItem>,
    pub allowed: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrProfileFormatScoreItem {
    pub format: i32,
    pub name: String,
    pub score: i32,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrQualityProfile {
    pub id: i32,
    pub name: String,
    pub upgrade_allowed: bool,
    pub cutoff: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub items: Vec<ArrQualityProfileItem>,
    pub min_format_score: i32,
    pub cutoff_format_score: i32,
    pub min_upgrade_format_score: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub format_items: Vec<ArrProfileFormatScoreItem>,
    pub language: Option<ArrLanguageRef>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrDelayProfile {
    pub id: i32,
    #[serde(default = "default_true")]
    pub enable_usenet: bool,
    #[serde(default = "default_true")]
    pub enable_torrent: bool,
    pub preferred_protocol: String,
    pub usenet_delay: i32,
    pub torrent_delay: i32,
    pub bypass_if_highest_quality: bool,
    pub bypass_if_above_custom_format_score: bool,
    pub minimum_custom_format_score: i32,
    pub order: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrPreferredTerm {
    pub key: String,
    pub value: i32,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrReleaseProfile {
    pub id: i32,
    pub name: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub required: Vec<String>,
    #[serde(deserialize_with = "deserialize_string_or_vec")]
    pub ignored: Vec<String>,
    pub indexer_id: i32,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub preferred: Vec<ArrPreferredTerm>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrNamingConfig {
    pub rename_movies: Option<bool>,
    pub rename_episodes: Option<bool>,
    pub replace_illegal_characters: Option<bool>,
    #[serde(deserialize_with = "deserialize_opt_int_or_string")]
    pub colon_replacement_format: Option<String>,
    pub custom_colon_replacement_format: Option<String>,
    #[serde(deserialize_with = "deserialize_opt_int_or_string")]
    pub multi_episode_style: Option<String>,
    pub movie_folder_format: Option<String>,
    pub standard_movie_format: Option<String>,
    pub series_folder_format: Option<String>,
    pub season_folder_format: Option<String>,
    pub specials_folder_format: Option<String>,
    pub standard_episode_format: Option<String>,
    pub daily_episode_format: Option<String>,
    pub anime_episode_format: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrMediaManagementConfig {
    pub copy_using_hardlinks: Option<bool>,
    pub import_extra_files: Option<bool>,
    pub extra_file_extensions: Option<String>,
    pub recycle_bin: Option<String>,
    pub recycle_bin_cleanup_days: Option<u32>,
    pub set_permissions_linux: Option<bool>,
    pub chmod_folder: Option<String>,
    pub chmod_file: Option<String>,
    pub chown_group: Option<String>,
    pub create_empty_movie_folders: Option<bool>,
    pub create_empty_series_folders: Option<bool>,
    pub delete_empty_folders: Option<bool>,
    pub minimum_free_space_when_importing: Option<u64>,
    pub unmonitor_previous_movies: Option<bool>,
    pub unmonitor_previous_episodes: Option<bool>,
    pub availability_delay: Option<i32>,
    pub episode_title_required: Option<String>,
    pub download_propers_and_repacks: Option<String>,
    pub use_script_import: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrRemotePathMapping {
    pub id: i64,
    pub host: String,
    pub remote_path: String,
    pub local_path: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrQualityRevision {
    pub version: i32,
    pub real: i32,
    pub is_repack: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrFileQuality {
    pub quality: ArrQualityRef,
    pub revision: Option<ArrQualityRevision>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrMediaInfo {
    pub video_codec: Option<String>,
    pub video_dynamic_range: Option<String>,
    pub video_dynamic_range_type: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<f64>,
    pub audio_languages: Option<String>,
    pub subtitles: Option<String>,
    pub resolution: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ArrIndexerFlags(pub Vec<String>);

impl<'de> Deserialize<'de> for ArrIndexerFlags {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let val = Value::deserialize(deserializer)?;
        let flags = match val {
            Value::Null => Vec::new(),
            Value::Number(n) => decode_indexer_flags_bitmask(n.as_u64().unwrap_or(0)),
            Value::Array(arr) => arr
                .into_iter()
                .filter_map(|v| {
                    v.as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .collect(),
            Value::String(s) => s
                .split([',', ' '])
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        Ok(Self(flags))
    }
}

/// Decodes standard Radarr/Sonarr v3 `indexerFlags` bitmasks into canonical flag names.
pub fn decode_indexer_flags_bitmask(mask: u64) -> Vec<String> {
    const FLAGS: &[(u64, &str)] = &[
        (1, "G_Freeleech"),
        (2, "G_Halfleech"),
        (4, "G_DoubleUpload"),
        (8, "PTP_Golden"),
        (16, "PTP_Approved"),
        (32, "G_Internal"),
        (128, "G_Scene"),
        (256, "G_Freeleech75"),
        (512, "G_Freeleech25"),
        (1024, "Nuked"),
    ];
    FLAGS
        .iter()
        .filter(|(bit, _)| mask & bit != 0)
        .map(|(_, name)| (*name).to_string())
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrMovieFile {
    pub id: i64,
    pub movie_id: i64,
    pub relative_path: String,
    pub size: i64,
    pub scene_name: Option<String>,
    pub original_file_path: Option<String>,
    pub release_group: Option<String>,
    pub edition: Option<String>,
    pub quality: ArrFileQuality,
    pub custom_format_score: Option<i32>,
    pub indexer_flags: ArrIndexerFlags,
    pub media_info: Option<ArrMediaInfo>,
    pub date_added: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrMovieCollectionRef {
    pub tmdb_id: i32,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrMovie {
    pub id: i64,
    pub title: String,
    pub original_title: Option<String>,
    pub sort_title: Option<String>,
    pub year: Option<i32>,
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub monitored: bool,
    pub minimum_availability: String,
    pub quality_profile_id: i32,
    pub path: String,
    pub root_folder_path: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
    pub collection: Option<ArrMovieCollectionRef>,
    pub has_file: bool,
    pub movie_file: Option<ArrMovieFile>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrCollection {
    pub id: i64,
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub monitored: bool,
    pub root_folder_path: Option<String>,
    pub quality_profile_id: i32,
    pub minimum_availability: String,
    pub search_on_add: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrSeason {
    pub season_number: i32,
    pub monitored: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrSeries {
    pub id: i64,
    pub title: String,
    pub sort_title: Option<String>,
    pub year: Option<i32>,
    pub tvdb_id: i32,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub series_type: String,
    #[serde(default = "default_true")]
    pub season_folder: bool,
    pub monitored: bool,
    pub monitor_new_items: Option<String>,
    pub quality_profile_id: i32,
    pub path: String,
    pub root_folder_path: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub seasons: Vec<ArrSeason>,
    pub network: Option<String>,
    pub air_time: Option<String>,
    pub statistics: Option<ArrSeriesStats>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrSeriesStats {
    pub episode_file_count: u64,
    pub episode_count: u64,
    pub size_on_disk: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrEpisode {
    pub id: i64,
    pub series_id: i64,
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_episode_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_date_utc: Option<String>,
    pub runtime: Option<i32>,
    pub monitored: bool,
    pub episode_file_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrEpisodeFile {
    pub id: i64,
    pub series_id: i64,
    pub season_number: i32,
    pub relative_path: String,
    pub size: i64,
    pub scene_name: Option<String>,
    pub original_file_path: Option<String>,
    pub release_group: Option<String>,
    pub quality: ArrFileQuality,
    pub custom_format_score: Option<i32>,
    pub indexer_flags: ArrIndexerFlags,
    pub media_info: Option<ArrMediaInfo>,
    pub date_added: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrImportExclusion {
    pub id: i64,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    #[serde(alias = "movieTitle")]
    pub title: String,
    #[serde(alias = "year")]
    pub movie_year: Option<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrBlocklistRecord {
    pub id: i64,
    pub movie_id: Option<i64>,
    pub series_id: Option<i64>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub episode_ids: Vec<i64>,
    pub source_title: String,
    pub protocol: String,
    pub indexer: Option<String>,
    pub date: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrBlocklistPage {
    pub page: u32,
    pub page_size: u32,
    pub total_records: u64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub records: Vec<ArrBlocklistRecord>,
}

/// Configurable lookback window when importing `*arr` `/api/v3/history`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrHistoryWindow {
    #[default]
    None,
    Days90,
    Days365,
    All,
}

impl ArrHistoryWindow {
    pub fn max_age_days(self) -> Option<i64> {
        match self {
            Self::Days90 => Some(90),
            Self::Days365 => Some(365),
            Self::None | Self::All => None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrDownloadClient {
    pub id: i64,
    pub name: String,
    pub enable: bool,
    pub protocol: String,
    pub priority: i32,
    pub remove_completed_downloads: bool,
    pub remove_failed_downloads: bool,
    pub implementation: String,
    pub fields: ArrSpecFields,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrIndexer {
    pub id: i64,
    pub name: String,
    pub enable_rss: bool,
    pub enable_automatic_search: bool,
    pub enable_interactive_search: bool,
    pub protocol: String,
    pub priority: i32,
    pub download_client_id: i64,
    pub implementation: String,
    pub fields: ArrSpecFields,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrNotification {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    pub fields: ArrSpecFields,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
    pub on_grab: bool,
    pub on_download: bool,
    pub on_upgrade: bool,
    pub on_rename: bool,
    pub on_movie_delete: bool,
    pub on_movie_file_delete: bool,
    pub on_series_delete: bool,
    pub on_episode_file_delete: bool,
    pub on_health_issue: bool,
    pub on_health_restored: bool,
    pub on_manual_interaction_required: bool,
    pub include_health_warnings: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrImportList {
    pub id: i64,
    pub name: String,
    #[serde(alias = "enable")]
    pub enabled: bool,
    pub enable_auto: Option<bool>,
    pub should_monitor: Option<String>,
    pub monitor: Option<String>,
    #[serde(alias = "searchForMissingEpisodes")]
    pub search_on_add: bool,
    pub root_folder_path: Option<String>,
    pub quality_profile_id: i32,
    pub list_type: Option<String>,
    pub implementation: String,
    pub fields: ArrSpecFields,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i32>,
    pub min_refresh_interval: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrHistoryRecord {
    pub id: i64,
    pub movie_id: Option<i64>,
    pub series_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub source_title: String,
    pub quality: ArrFileQuality,
    pub custom_format_score: Option<i32>,
    pub date: Option<String>,
    pub download_id: Option<String>,
    #[serde(deserialize_with = "deserialize_opt_int_or_string")]
    pub event_type: Option<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub data: Map<String, Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrHistoryPage {
    pub page: u32,
    pub page_size: u32,
    pub total_records: u64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub records: Vec<ArrHistoryRecord>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ArrFetchOptions {
    pub include_download_clients: bool,
    pub include_indexers: bool,
    pub include_notifications: bool,
    pub include_import_lists: bool,
    pub history_window: ArrHistoryWindow,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ArrPhase2Snapshot {
    pub download_clients: Vec<ArrDownloadClient>,
    pub indexers: Vec<ArrIndexer>,
    pub notifications: Vec<ArrNotification>,
    pub import_lists: Vec<ArrImportList>,
    pub history: Vec<ArrHistoryRecord>,
}

/// Lightweight summary used by `inspect()` to count Phase-2 resources and detect Prowlarr indexers
/// without transferring or persisting redacted credentials.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ArrConnectionSummary {
    pub id: i64,
    pub name: String,
    pub implementation: String,
    #[serde(alias = "enabled")]
    pub enable: bool,
    pub fields: ArrSpecFields,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArrInspectSnapshot {
    pub source_kind: ArrSourceKind,
    pub status: ArrSystemStatus,
    pub root_folders: Vec<ArrRootFolder>,
    pub tags: Vec<ArrTag>,
    pub quality_definitions: Vec<ArrQualityDefinition>,
    pub custom_formats: Vec<ArrCustomFormat>,
    pub quality_profiles: Vec<ArrQualityProfile>,
    pub delay_profiles: Vec<ArrDelayProfile>,
    pub release_profiles: Vec<ArrReleaseProfile>,
    pub remote_path_mappings: Vec<ArrRemotePathMapping>,
    pub naming_config: Option<ArrNamingConfig>,
    pub media_management_config: Option<ArrMediaManagementConfig>,
    pub movies_count: u64,
    pub movie_files_count: u64,
    pub series_count: u64,
    pub episode_files_count: u64,
    pub collections_count: u64,
    pub exclusions_count: u64,
    pub blocklist_total: u64,
    pub download_clients_count: u64,
    pub indexers_count: u64,
    pub prowlarr_indexers_count: u64,
    pub media_servers_count: u64,
    pub notifications_count: u64,
    pub import_lists_count: u64,
    pub phase2: ArrPhase2Snapshot,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ArrCoreSnapshot {
    pub source_kind: ArrSourceKind,
    pub status: ArrSystemStatus,
    pub root_folders: Vec<ArrRootFolder>,
    pub tags: Vec<ArrTag>,
    pub quality_definitions: Vec<ArrQualityDefinition>,
    pub custom_formats: Vec<ArrCustomFormat>,
    pub quality_profiles: Vec<ArrQualityProfile>,
    pub delay_profiles: Vec<ArrDelayProfile>,
    pub release_profiles: Vec<ArrReleaseProfile>,
    pub remote_path_mappings: Vec<ArrRemotePathMapping>,
    pub naming_config: Option<ArrNamingConfig>,
    pub media_management_config: Option<ArrMediaManagementConfig>,
    pub collections: Vec<ArrCollection>,
    pub movies: Vec<ArrMovie>,
    pub series: Vec<ArrSeries>,
    pub series_episodes: HashMap<i64, Vec<ArrEpisode>>,
    pub series_episode_files: HashMap<i64, Vec<ArrEpisodeFile>>,
    pub exclusions: Vec<ArrImportExclusion>,
    pub blocklist: Vec<ArrBlocklistRecord>,
    pub phase2: ArrPhase2Snapshot,
    pub warnings: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// Accepts either a JSON array of strings (Sonarr v4) or a comma-separated string (Sonarr v3).
fn deserialize_string_or_vec<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let val = Value::deserialize(deserializer)?;
    let out = match val {
        Value::Null => Vec::new(),
        Value::Array(items) => items
            .into_iter()
            .filter_map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .collect(),
        Value::String(s) => s
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    Ok(out)
}

/// Accepts either an integer enum code (Radarr/Sonarr v3/v4) or a string name for naming enums.
fn deserialize_opt_int_or_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let val = Value::deserialize(deserializer)?;
    Ok(match val {
        Value::Null => None,
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    })
}
