//! Public TheTVDB v4 output DTOs and internal raw JSON wire deserializers.
//!
//! Owns `TvdbPreferences`, `TvdbTestOutcome`, `TvdbSeriesExtended`, `TvdbSeasonSummary`,
//! `TvdbEpisode`, `TvdbSearchResult`, `TvdbUpdateRecord`, artwork URL normalization, and raw
//! serde structs. Does *not* perform HTTP calls (`tvdb::mod`).
//! Invariant: all nullable TVDB arrays/maps use `deserialize_null_default`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::metadata::deserialize_null_default;

use super::lang::{bcp47_to_tvdb_lang, iso2_to_tvdb_country};

pub const TVDB_ARTWORK_BASE: &str = "https://artworks.thetvdb.com";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbPreferences {
    pub language: String,
    pub region: String,
    pub prefer_english_titles: bool,
}

impl Default for TvdbPreferences {
    fn default() -> Self {
        Self {
            language: "en-US".to_string(),
            region: "US".to_string(),
            prefer_english_titles: true,
        }
    }
}

impl TvdbPreferences {
    /// Returns the preferred TVDB language ID (e.g. `"eng"`, `"deu"`, `"pt"`, `"zhtw"`).
    /// Falls back to `"eng"` for unmapped languages only when `prefer_english_titles` is enabled.
    pub fn preferred_tvdb_lang(&self) -> Option<&'static str> {
        bcp47_to_tvdb_lang(&self.language).or_else(|| self.prefer_english_titles.then_some("eng"))
    }

    /// Returns the TVDB language ID for episode translation routes, returning `None` (native/default
    /// language) when `language` is English but `prefer_english_titles` is disabled.
    pub fn preferred_tvdb_episode_lang(&self) -> Option<&'static str> {
        match bcp47_to_tvdb_lang(&self.language) {
            Some("eng") => self.prefer_english_titles.then_some("eng"),
            Some(code) => Some(code),
            None => self.prefer_english_titles.then_some("eng"),
        }
    }

    /// Returns the preferred TVDB 3-letter country code (e.g. `"usa"`, `"gbr"`).
    pub fn preferred_tvdb_country(&self) -> Option<&'static str> {
        iso2_to_tvdb_country(&self.region)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TvdbTestOutcome {
    pub ok: bool,
    /// `"relay"` when using keyless caching relay, `"user_pin"` with a Subscriber PIN, else `"project_key"`.
    pub mode: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbSeasonSummary {
    pub season_number: i32,
    pub name: Option<String>,
    pub poster_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbSeriesExtended {
    pub tvdb_id: i32,
    pub name: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub slug: Option<String>,
    pub overview: Option<String>,
    pub first_aired: Option<String>,
    pub last_aired: Option<String>,
    pub next_aired: Option<String>,
    pub status: Option<String>,
    pub year: Option<i32>,
    pub original_language: Option<String>,
    pub original_country: Option<String>,
    pub poster_url: Option<String>,
    #[serde(default)]
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub banner_url: Option<String>,
    #[serde(default)]
    pub clearlogo_url: Option<String>,
    #[serde(default)]
    pub runtime_mins: Option<i32>,
    #[serde(default)]
    pub network_name: Option<String>,
    #[serde(default)]
    pub content_rating: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub airs_days: Vec<String>,
    #[serde(default)]
    pub airs_time: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    pub aliases: Vec<String>,
    pub season_numbers: Vec<i32>,
    #[serde(default)]
    pub seasons: Vec<TvdbSeasonSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbSearchResult {
    pub tvdb_id: i32,
    pub name: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub status: Option<String>,
    pub original_language: Option<String>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i32>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbEpisode {
    pub id: i64,
    pub season_number: i32,
    pub episode_number: i32,
    pub absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_mins: Option<i32>,
    pub image_url: Option<String>,
    #[serde(default)]
    pub airs_before_season: Option<i32>,
    #[serde(default)]
    pub airs_before_episode: Option<i32>,
    #[serde(default)]
    pub airs_after_season: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvdbUpdateRecord {
    pub entity_type: String,
    pub record_id: i64,
    #[serde(default)]
    pub series_id: Option<i32>,
    pub method: String,
    pub timestamp: i64,
}

/// Paginated TVDB `/updates` response carrying whether upstream still had more pages after `max_pages`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TvdbUpdatesPage {
    pub records: Vec<TvdbUpdateRecord>,
    pub truncated: bool,
}

/// Result of fetching paginated TVDB episodes, exposing whether pagination caps truncated the series.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TvdbEpisodesFetch {
    pub episodes: Vec<TvdbEpisode>,
    pub truncated: bool,
}

/// Normalizes a TVDB artwork path into an absolute HTTPS URL when needed, rejecting control
/// characters, path traversal (`..`), and protocol-relative (`//...`) URLs.
pub(super) fn normalize_tvdb_image_url(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_control())
        || trimmed.contains("..")
        || trimmed.starts_with("//")
    {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(trimmed);
    }
    if trimmed.starts_with('/') {
        return Some(format!("{TVDB_ARTWORK_BASE}{trimmed}"));
    }
    if trimmed.starts_with("banners/") {
        return Some(format!("{TVDB_ARTWORK_BASE}/{trimmed}"));
    }
    Some(format!("{TVDB_ARTWORK_BASE}/banners/{trimmed}"))
}

// ---------------------------------------------------------------------------
// Raw TVDB v4 wire structs
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct TvdbLoginResponse {
    pub data: Option<TvdbLoginData>,
}

#[derive(Deserialize)]
pub(super) struct TvdbLoginData {
    pub token: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbSeriesExtendedResponse {
    pub data: Option<TvdbSeriesExtendedRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbSeriesExtendedRaw {
    pub id: i32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub first_aired: Option<String>,
    #[serde(default)]
    pub last_aired: Option<String>,
    #[serde(default)]
    pub next_aired: Option<String>,
    #[serde(default)]
    pub status: Option<TvdbStatusRaw>,
    #[serde(default)]
    pub year: Option<TvdbYearRaw>,
    #[serde(default)]
    pub original_language: Option<String>,
    #[serde(default)]
    pub original_country: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub average_runtime: Option<i32>,
    #[serde(default)]
    pub original_network: Option<TvdbCompanyRaw>,
    #[serde(default)]
    pub latest_network: Option<TvdbCompanyRaw>,
    #[serde(default)]
    pub airs_days: Option<TvdbAirsDaysRaw>,
    #[serde(default)]
    pub airs_time: Option<String>,
    #[serde(default)]
    pub default_season_type: Option<i64>,
    #[serde(default)]
    pub translations: Option<TvdbTranslationsRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub genres: Vec<TvdbGenreRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub content_ratings: Vec<TvdbContentRatingRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub artworks: Vec<TvdbArtworkRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub remote_ids: Vec<TvdbRemoteIdRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub aliases: Vec<TvdbAliasRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub seasons: Vec<TvdbSeasonRaw>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum TvdbYearRaw {
    Int(i32),
    Str(String),
}

impl TvdbYearRaw {
    pub(super) fn as_year(&self) -> Option<i32> {
        match self {
            Self::Int(v) if *v > 0 => Some(*v),
            Self::Str(s) => s.trim().parse::<i32>().ok().filter(|&v| v > 0),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct TvdbStatusRaw {
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbCompanyRaw {
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbGenreRaw {
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbContentRatingRaw {
    pub name: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbAirsDaysRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub sunday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub monday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tuesday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub wednesday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub thursday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub friday: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub saturday: bool,
}

impl TvdbAirsDaysRaw {
    pub(super) fn to_vec(&self) -> Vec<String> {
        let pairs = [
            (self.sunday, "sunday"),
            (self.monday, "monday"),
            (self.tuesday, "tuesday"),
            (self.wednesday, "wednesday"),
            (self.thursday, "thursday"),
            (self.friday, "friday"),
            (self.saturday, "saturday"),
        ];
        pairs
            .into_iter()
            .filter(|&(flag, _)| flag)
            .map(|(_, name)| name.to_string())
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbTranslationsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name_translations: Vec<TvdbNameTranslationRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overview_translations: Vec<TvdbOverviewTranslationRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbNameTranslationRaw {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub is_alias: Option<bool>,
    #[serde(default)]
    pub is_primary: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub aliases: Vec<Option<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbOverviewTranslationRaw {
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbArtworkRaw {
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<i32>,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub season_id: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbRemoteIdRaw {
    pub id: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<i32>,
    #[serde(default)]
    pub source_name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbAliasRaw {
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbSeasonTypeRaw {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbSeasonRaw {
    #[serde(default)]
    pub id: Option<i64>,
    pub number: Option<i32>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(rename = "type", default)]
    pub season_type: Option<TvdbSeasonTypeRaw>,
}

#[derive(Deserialize)]
pub(super) struct TvdbEpisodesResponse {
    pub data: Option<TvdbEpisodesDataRaw>,
    pub links: Option<TvdbLinksRaw>,
}

#[derive(Deserialize)]
pub(super) struct TvdbEpisodesDataRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub episodes: Vec<TvdbEpisodeRaw>,
}

#[derive(Deserialize)]
pub(super) struct TvdbLinksRaw {
    pub next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbEpisodeRaw {
    pub id: i64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub aired: Option<String>,
    #[serde(default)]
    pub runtime: Option<i32>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub season_number: Option<i32>,
    #[serde(default)]
    pub number: Option<i32>,
    #[serde(default)]
    pub absolute_number: Option<i32>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub airs_before_season: Option<i32>,
    #[serde(default)]
    pub airs_before_episode: Option<i32>,
    #[serde(default)]
    pub airs_after_season: Option<i32>,
}

#[derive(Deserialize)]
pub(super) struct TvdbSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub data: Vec<TvdbSearchItemRaw>,
}

#[derive(Deserialize)]
pub(super) struct TvdbSearchItemRaw {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub tvdb_id: Option<TvdbYearRaw>,
    #[serde(rename = "objectID", default)]
    pub object_id: Option<String>,
    #[serde(default)]
    pub id: Option<TvdbYearRaw>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub name_translated: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub translations: HashMap<String, Option<String>>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overviews: HashMap<String, Option<String>>,
    #[serde(default)]
    pub year: Option<TvdbYearRaw>,
    #[serde(default)]
    pub first_air_time: Option<String>,
    #[serde(default)]
    pub image_url: Option<String>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub primary_language: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub remote_ids: Vec<TvdbRemoteIdRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub aliases: Vec<Option<String>>,
}

#[derive(Deserialize)]
pub(super) struct TvdbRemoteIdSearchResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub data: Vec<TvdbRemoteIdMatchRaw>,
}

#[derive(Deserialize)]
pub(super) struct TvdbRemoteIdMatchRaw {
    #[serde(default)]
    pub series: Option<TvdbRemoteSeriesRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbRemoteSeriesRaw {
    pub id: i32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub first_aired: Option<String>,
    #[serde(default)]
    pub year: Option<TvdbYearRaw>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub status: Option<TvdbStatusRaw>,
    #[serde(default)]
    pub original_language: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TvdbUpdatesResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub data: Vec<TvdbUpdateRaw>,
    pub links: Option<TvdbLinksRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TvdbUpdateRaw {
    #[serde(default)]
    pub entity_type: Option<String>,
    #[serde(default)]
    pub record_id: Option<i64>,
    #[serde(default)]
    pub series_id: Option<i32>,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub method_int: Option<i32>,
    #[serde(default)]
    pub time_stamp: Option<i64>,
}

/// Extracts `(imdb_id, tmdb_id)` from TVDB v4 `remoteIds` entries, matching both
/// `sourceName` labels and TVDB numeric `type` codes (`2` = IMDb, `12` = TMDB).
pub(super) fn extract_remote_ids(remote_ids: &[TvdbRemoteIdRaw]) -> (Option<String>, Option<i32>) {
    let mut imdb_id = None;
    let mut tmdb_id = None;
    for rem in remote_ids {
        let Some(val) = rem.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let source = rem
            .source_name
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let is_tt_imdb = val.len() > 2
            && val.starts_with("tt")
            && val[2..].bytes().all(|b| b.is_ascii_digit());
        if imdb_id.is_none() && (source == "imdb" || rem.kind == Some(2) || is_tt_imdb) {
            imdb_id = Some(val.to_string());
        } else if tmdb_id.is_none()
            && (source == "themoviedb.com"
                || source == "tmdb"
                || source == "the movie db"
                || rem.kind == Some(12))
            && let Some(parsed) = val
                .split('-')
                .next()
                .and_then(|head| head.trim().parse::<i32>().ok())
                .filter(|&v| v > 0)
        {
            tmdb_id = Some(parsed);
        }
    }
    (imdb_id, tmdb_id)
}
