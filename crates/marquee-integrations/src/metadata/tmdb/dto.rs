//! Public TMDB output DTOs and internal raw JSON wire deserialization structs.
//!
//! Owns all `Tmdb*` public types, `TmdbPreferences`, `episode_group_type_label`, raw serde
//! response structs, and `collect_tmdb_alternative_titles`. Does *not* perform HTTP calls
//! (see `tmdb::mod`, `tmdb::movies`, `tmdb::tv`, `tmdb::discover`).
//! Invariant: raw fields use `deserialize_null_default` for nullable TMDB arrays/objects.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::metadata::deserialize_null_default;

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

#[derive(Deserialize)]
pub(super) struct TmdbPagedMovies {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbMovieRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbMovieRaw {
    pub(super) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) title: String,
    pub(super) original_title: Option<String>,
    pub(super) release_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPagedTv {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbTvRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvRaw {
    pub(super) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) name: String,
    pub(super) original_name: Option<String>,
    pub(super) first_air_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPagedMulti {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbMultiRaw {
    pub(super) id: i32,
    pub(super) media_type: Option<String>,
    pub(super) title: Option<String>,
    pub(super) name: Option<String>,
    pub(super) release_date: Option<String>,
    pub(super) first_air_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct TmdbGenre {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) name: String,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbExternalIds {
    pub(super) imdb_id: Option<String>,
    pub(super) tvdb_id: Option<i32>,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbReleaseDatesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbReleaseCountry>,
}

#[derive(Deserialize)]
pub(super) struct TmdbReleaseCountry {
    pub(super) iso_3166_1: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) release_dates: Vec<TmdbReleaseEntry>,
}

#[derive(Deserialize)]
pub(super) struct TmdbReleaseEntry {
    pub(super) certification: Option<String>,
    pub(super) release_date: Option<String>,
    #[serde(rename = "type")]
    pub(super) release_type: Option<i32>,
}

#[derive(Deserialize)]
pub(super) struct TmdbCollectionRaw {
    pub(super) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) name: String,
}

#[derive(Deserialize)]
pub(super) struct TmdbCollectionDetailRaw {
    pub(super) id: i32,
    pub(super) name: String,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) parts: Vec<TmdbMovieRaw>,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbMovieCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) cast: Vec<TmdbMovieCastRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) crew: Vec<TmdbMovieCrewRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbMovieCastRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) character: Option<String>,
    pub(super) profile_path: Option<String>,
    #[serde(default)]
    pub(super) order: Option<i32>,
    #[serde(default)]
    pub(super) known_for_department: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbMovieCrewRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) department: Option<String>,
    pub(super) job: Option<String>,
    pub(super) profile_path: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvCreatorRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) profile_path: Option<String>,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbTvAggregateCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) cast: Vec<TmdbTvAggregateCastRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) crew: Vec<TmdbTvAggregateCrewRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvAggregateCastRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) profile_path: Option<String>,
    #[serde(default)]
    pub(super) order: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) roles: Vec<TmdbTvAggregateRoleRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvAggregateRoleRaw {
    pub(super) character: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvAggregateCrewRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) department: Option<String>,
    pub(super) profile_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) jobs: Vec<TmdbTvAggregateJobRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvAggregateJobRaw {
    pub(super) job: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPagedPeople {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbPersonSearchRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPersonSearchRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) profile_path: Option<String>,
    pub(super) known_for_department: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) popularity: f64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) known_for: Vec<TmdbPersonKnownForRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPersonKnownForRaw {
    pub(super) title: Option<String>,
    pub(super) name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPersonDetailRaw {
    pub(super) id: i32,
    pub(super) name: Option<String>,
    pub(super) biography: Option<String>,
    pub(super) birthday: Option<String>,
    pub(super) deathday: Option<String>,
    pub(super) place_of_birth: Option<String>,
    pub(super) known_for_department: Option<String>,
    pub(super) profile_path: Option<String>,
    pub(super) imdb_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) popularity: f64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) combined_credits: TmdbPersonCombinedCreditsRaw,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbPersonCombinedCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) cast: Vec<TmdbPersonCreditRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) crew: Vec<TmdbPersonCreditRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbPersonCreditRaw {
    pub(super) id: i32,
    pub(super) media_type: Option<String>,
    pub(super) title: Option<String>,
    pub(super) name: Option<String>,
    pub(super) release_date: Option<String>,
    pub(super) first_air_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) character: Option<String>,
    pub(super) department: Option<String>,
    pub(super) job: Option<String>,
    pub(super) vote_average: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) popularity: f64,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbMovieAlternativeTitlesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) titles: Vec<TmdbAlternativeTitleEntry>,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbTvAlternativeTitlesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbAlternativeTitleEntry>,
}

#[derive(Deserialize)]
pub(super) struct TmdbAlternativeTitleEntry {
    #[serde(default)]
    pub(super) iso_3166_1: String,
    #[serde(default)]
    pub(super) title: String,
}

pub(super) fn collect_tmdb_alternative_titles(
    entries: &[TmdbAlternativeTitleEntry],
    preferred_region: &str,
    primary_title: &str,
) -> Vec<String> {
    const MAX_ALT_TITLES: usize = 12;
    let is_relevant_region = |iso: &str| {
        iso.is_empty()
            || iso.eq_ignore_ascii_case(preferred_region)
            || matches!(
                iso.to_ascii_uppercase().as_str(),
                "US" | "GB" | "UK" | "CA" | "AU"
            )
    };
    let mut out = Vec::new();
    let mut seen: Vec<String> = vec![primary_title.trim().to_ascii_lowercase()];
    for entry in entries {
        if !is_relevant_region(entry.iso_3166_1.trim()) {
            continue;
        }
        let t = entry.title.trim();
        if t.is_empty() || t.chars().count() > 200 {
            continue;
        }
        let key = t.to_ascii_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            out.push(t.to_string());
            if out.len() >= MAX_ALT_TITLES {
                break;
            }
        }
    }
    out
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbImagesRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) logos: Vec<TmdbImageEntryRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbImageEntryRaw {
    pub(super) file_path: Option<String>,
    pub(super) iso_639_1: Option<String>,
    pub(super) vote_average: Option<f64>,
    pub(super) vote_count: Option<i32>,
}

/// Selects the best raster (non-SVG) clearlogo URL from TMDB `images.logos`, ranking
/// preferred language > English > language-neutral > other, then PNG over other raster formats,
/// then vote average and vote count.
pub(super) fn select_best_tmdb_logo(
    images: Option<&TmdbImagesRaw>,
    preferred_lang: &str,
) -> Option<String> {
    let logos = &images?.logos;
    let pref2 = preferred_lang
        .split(['-', '_'])
        .next()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let mut best: Option<(u8, u8, i64, i32, &str)> = None;
    for entry in logos {
        let Some(fp) = entry
            .file_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let lower_fp = fp.to_ascii_lowercase();
        if lower_fp.ends_with(".svg") {
            continue;
        }
        let is_png = u8::from(lower_fp.ends_with(".png"));
        let lang_rank = match entry
            .iso_639_1
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(l) if pref2.as_deref().is_some_and(|p| l.eq_ignore_ascii_case(p)) => 4,
            Some(l) if l.eq_ignore_ascii_case("en") => 3,
            None => 2,
            Some(_) => 1,
        };
        let score_key = entry
            .vote_average
            .filter(|v| v.is_finite())
            .map(|v| (v * 100.0) as i64)
            .unwrap_or(0);
        let votes = entry.vote_count.unwrap_or(0);
        let key = (lang_rank, is_png, score_key, votes);
        let replace = match best {
            None => true,
            Some((bl, bp, bs, bv, _)) => key > (bl, bp, bs, bv),
        };
        if replace {
            best = Some((lang_rank, is_png, score_key, votes, fp));
        }
    }
    best.and_then(|(_, _, _, _, fp)| super::image_url(super::TMDB_IMAGE_BASE, Some(fp.to_string())))
}

#[derive(Deserialize)]
pub(super) struct TmdbMovieDetailRaw {
    pub(super) id: i32,
    pub(super) title: String,
    #[serde(default)]
    pub(super) original_title: Option<String>,
    pub(super) release_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) status: Option<String>,
    pub(super) original_language: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) runtime: Option<i32>,
    pub(super) imdb_id: Option<String>,
    pub(super) vote_average: Option<f64>,
    pub(super) vote_count: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) release_dates: TmdbReleaseDatesWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) alternative_titles: TmdbMovieAlternativeTitlesWrapper,
    pub(super) belongs_to_collection: Option<TmdbCollectionRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) credits: TmdbMovieCreditsRaw,
    #[serde(default)]
    pub(super) images: Option<TmdbImagesRaw>,
}

#[derive(Default, Deserialize)]
pub(super) struct TmdbContentRatingsWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbContentRatingEntry>,
}

#[derive(Deserialize)]
pub(super) struct TmdbContentRatingEntry {
    pub(super) iso_3166_1: String,
    pub(super) rating: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbSeasonRaw {
    pub(super) season_number: i32,
    pub(super) name: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) air_date: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct TmdbAirEpisodeRef {
    #[serde(default)]
    pub(super) runtime: Option<i32>,
}

#[derive(Deserialize)]
pub(super) struct TmdbTvDetailRaw {
    pub(super) id: i32,
    pub(super) name: String,
    #[serde(default)]
    pub(super) original_name: Option<String>,
    pub(super) first_air_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) status: Option<String>,
    #[serde(rename = "type", default)]
    pub(super) show_type: Option<String>,
    pub(super) original_language: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) vote_average: Option<f64>,
    pub(super) vote_count: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) episode_run_time: Vec<i32>,
    #[serde(default)]
    pub(super) last_episode_to_air: Option<TmdbAirEpisodeRef>,
    #[serde(default)]
    pub(super) next_episode_to_air: Option<TmdbAirEpisodeRef>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) networks: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) content_ratings: TmdbContentRatingsWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) alternative_titles: TmdbTvAlternativeTitlesWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) seasons: Vec<TmdbSeasonRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) created_by: Vec<TmdbTvCreatorRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) aggregate_credits: TmdbTvAggregateCreditsRaw,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) credits: TmdbMovieCreditsRaw,
    #[serde(default)]
    pub(super) images: Option<TmdbImagesRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbSeasonDetailRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) episodes: Vec<TmdbEpisodeRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeRaw {
    pub(super) season_number: Option<i32>,
    pub(super) episode_number: i32,
    pub(super) name: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) air_date: Option<String>,
    pub(super) runtime: Option<i32>,
}

#[derive(Deserialize)]
pub(super) struct TmdbFindResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) movie_results: Vec<TmdbMultiRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) tv_results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeGroupsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbEpisodeGroupRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeGroupRaw {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    pub(super) group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) episode_count: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) group_count: i32,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeGroupDetailRaw {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    pub(super) group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) groups: Vec<TmdbEpisodeGroupBucketRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeGroupBucketRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) order: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) episodes: Vec<TmdbEpisodeGroupItemRaw>,
}

#[derive(Deserialize)]
pub(super) struct TmdbEpisodeGroupItemRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) order: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) episode_number: i32,
    #[serde(default)] pub(super) name: Option<String>,
    #[serde(default)] pub(super) overview: Option<String>,
    #[serde(default)] pub(super) air_date: Option<String>,
    #[serde(default)] pub(super) runtime: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TmdbDiscoverPaged {
    #[serde(default)] pub(super) page: Option<u32>,
    #[serde(default)] pub(super) total_pages: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) results: Vec<TmdbDiscoverRaw>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TmdbListPageRaw {
    #[serde(default)] pub(super) page: Option<u32>,
    #[serde(default)] pub(super) total_pages: Option<u32>,
    #[serde(default)] pub(super) item_count: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) items: Vec<TmdbDiscoverRaw>,
}

#[derive(Debug, Deserialize)]
pub(super) struct TmdbDiscoverRaw {
    pub(super) id: i32,
    pub(super) media_type: Option<String>,
    pub(super) title: Option<String>,
    pub(super) name: Option<String>,
    pub(super) release_date: Option<String>,
    pub(super) first_air_date: Option<String>,
    pub(super) overview: Option<String>,
    pub(super) poster_path: Option<String>,
    pub(super) backdrop_path: Option<String>,
    pub(super) vote_average: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(super) popularity: f64,
}
