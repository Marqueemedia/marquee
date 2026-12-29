//! Public TMDB output DTOs and module entry point for internal raw wire structs.
//!
//! Owns all `Tmdb*` public types, `TmdbPreferences`, and `episode_group_type_label`. Re-exports
//! internal raw serde response structs from `dto::raw_media` and `dto::raw_people_discover`.
//! Does *not* perform HTTP calls (see `tmdb::mod`, `tmdb::movies`, `tmdb::tv`, `tmdb::discover`).
//! Invariant: raw wire structs use `deserialize_null_default` for nullable TMDB arrays/objects.

mod raw_media;
mod raw_people_discover;

pub(super) use self::raw_media::*;
pub(super) use self::raw_people_discover::*;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{DEFAULT_TMDB_LANGUAGE, DEFAULT_TMDB_REGION};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbPreferences {
    pub language: String,
    pub region: String,
    pub include_adult: bool,
}

impl Default for TmdbPreferences {
    fn default() -> Self {
        Self {
            language: DEFAULT_TMDB_LANGUAGE.to_string(),
            region: DEFAULT_TMDB_REGION.to_string(),
            include_adult: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct TmdbTestOutcome {
    pub ok: bool,
    pub token_type: String,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbSearchResult {
    pub tmdb_id: i32,
    pub title: String,
    #[serde(default)]
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbMultiSearchResult {
    pub tmdb_id: i32,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbCreditPerson {
    pub tmdb_id: i32,
    pub name: String,
    /// `"cast"` or `"crew"`
    pub credit_type: String,
    pub department: Option<String>,
    pub job: Option<String>,
    pub character_name: Option<String>,
    pub profile_url: Option<String>,
    pub billing_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbMovieDetails {
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub clearlogo_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
    #[serde(default)]
    pub vote_count: Option<i32>,
    pub original_language: Option<String>,
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    #[serde(default)]
    pub studio: Option<String>,
    #[serde(default)]
    pub popularity: Option<f64>,
    #[serde(default)]
    pub youtube_trailer_id: Option<String>,
    pub collection_tmdb_id: Option<i32>,
    pub collection_name: Option<String>,
    #[serde(default)]
    pub alternative_titles: Vec<String>,
    #[serde(default)]
    pub credits: Vec<TmdbCreditPerson>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbSeasonSummary {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeSummary {
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbTvDetails {
    pub tmdb_id: i32,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub original_name: Option<String>,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub clearlogo_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub content_rating: Option<String>,
    #[serde(default)]
    pub vote_average: Option<f64>,
    #[serde(default)]
    pub vote_count: Option<i32>,
    pub original_language: Option<String>,
    pub network_name: Option<String>,
    #[serde(default)]
    pub show_type: Option<String>,
    #[serde(default)]
    pub alternative_titles: Vec<String>,
    pub seasons: Vec<TmdbSeasonSummary>,
    #[serde(default)]
    pub credits: Vec<TmdbCreditPerson>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbCollectionPart {
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbCollectionDetails {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub parts: Vec<TmdbCollectionPart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupSummary {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub group_type: i32,
    pub group_type_label: String,
    pub episode_count: i32,
    pub group_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupSeason {
    pub order: i32,
    pub name: String,
    pub episodes: Vec<TmdbEpisodeSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TmdbEpisodeGroupDetails {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub group_type: i32,
    pub group_type_label: String,
    pub groups: Vec<TmdbEpisodeGroupSeason>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TmdbDiscoverEntry {
    pub tmdb_id: i32,
    /// `"movies"` | `"tv"`
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub vote_average: Option<f64>,
    pub popularity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TmdbDiscoverPage {
    pub page: u32,
    pub total_pages: u32,
    pub items: Vec<TmdbDiscoverEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TmdbPersonSearchResult {
    pub tmdb_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    pub known_for_department: Option<String>,
    pub popularity: f64,
    pub known_for_titles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TmdbPersonCreditEntry {
    pub tmdb_id: i32,
    /// `"movie"` | `"series"`
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    /// `"cast"` | `"crew"`
    pub credit_type: String,
    pub character_name: Option<String>,
    pub department: Option<String>,
    pub job: Option<String>,
    pub vote_average: Option<f64>,
    pub popularity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, ToSchema)]
pub struct TmdbPersonDetails {
    pub tmdb_id: i32,
    pub imdb_id: Option<String>,
    pub name: String,
    pub biography: Option<String>,
    pub birthday: Option<String>,
    pub deathday: Option<String>,
    pub place_of_birth: Option<String>,
    pub known_for_department: Option<String>,
    pub profile_url: Option<String>,
    pub popularity: f64,
    pub credits: Vec<TmdbPersonCreditEntry>,
}

/// Maps a TMDB numeric episode group type (1–7) to its human-readable label.
pub fn episode_group_type_label(group_type: i32) -> &'static str {
    match group_type {
        1 => "Original Air Date",
        2 => "Absolute",
        3 => "DVD",
        4 => "Digital",
        5 => "Story Arc",
        6 => "Production",
        7 => "TV",
        _ => "Custom",
    }
}
