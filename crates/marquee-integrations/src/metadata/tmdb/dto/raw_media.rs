//! Internal TMDB raw JSON wire structs for movies, TV shows, seasons, collections, and artwork.
//!
//! Owns raw serde wire types for media search/detail endpoints plus `collect_tmdb_alternative_titles`
//! and `select_best_tmdb_logo`. Does *not* own public `Tmdb*` output DTOs (`dto::mod`) or
//! people/discover raw structs (`dto::raw_people_discover`).
//! Invariant: nullable TMDB arrays/objects use `deserialize_null_default`.

use serde::Deserialize;

use crate::metadata::deserialize_null_default;

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPagedMovies {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbMovieRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieRaw {
    pub(in crate::metadata::tmdb) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) title: String,
    pub(in crate::metadata::tmdb) original_title: Option<String>,
    pub(in crate::metadata::tmdb) release_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPagedTv {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbTvRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvRaw {
    pub(in crate::metadata::tmdb) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) name: String,
    pub(in crate::metadata::tmdb) original_name: Option<String>,
    pub(in crate::metadata::tmdb) first_air_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPagedMulti {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMultiRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) media_type: Option<String>,
    pub(in crate::metadata::tmdb) title: Option<String>,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) release_date: Option<String>,
    pub(in crate::metadata::tmdb) first_air_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbGenre {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) name: String,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbNamedEntity {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) name: String,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbVideosWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbVideoRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbVideoRaw {
    #[serde(default)]
    pub(in crate::metadata::tmdb) site: Option<String>,
    #[serde(default, rename = "type")]
    pub(in crate::metadata::tmdb) video_type: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) key: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) official: bool,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbExternalIds {
    pub(in crate::metadata::tmdb) imdb_id: Option<String>,
    pub(in crate::metadata::tmdb) tvdb_id: Option<i32>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbReleaseDatesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbReleaseCountry>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbReleaseCountry {
    pub(in crate::metadata::tmdb) iso_3166_1: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) release_dates: Vec<TmdbReleaseEntry>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbReleaseEntry {
    pub(in crate::metadata::tmdb) certification: Option<String>,
    pub(in crate::metadata::tmdb) release_date: Option<String>,
    #[serde(rename = "type")]
    pub(in crate::metadata::tmdb) release_type: Option<i32>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbCollectionRaw {
    pub(in crate::metadata::tmdb) id: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) name: String,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbCollectionDetailRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: String,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) parts: Vec<TmdbMovieRaw>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) cast: Vec<TmdbMovieCastRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) crew: Vec<TmdbMovieCrewRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieCastRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) character: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) order: Option<i32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) known_for_department: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieCrewRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) department: Option<String>,
    pub(in crate::metadata::tmdb) job: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvCreatorRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAggregateCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) cast: Vec<TmdbTvAggregateCastRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) crew: Vec<TmdbTvAggregateCrewRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAggregateCastRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) order: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) roles: Vec<TmdbTvAggregateRoleRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAggregateRoleRaw {
    pub(in crate::metadata::tmdb) character: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAggregateCrewRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) department: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) jobs: Vec<TmdbTvAggregateJobRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAggregateJobRaw {
    pub(in crate::metadata::tmdb) job: Option<String>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieAlternativeTitlesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) titles: Vec<TmdbAlternativeTitleEntry>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvAlternativeTitlesWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbAlternativeTitleEntry>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbAlternativeTitleEntry {
    #[serde(default)]
    pub(in crate::metadata::tmdb) iso_3166_1: String,
    #[serde(default)]
    pub(in crate::metadata::tmdb) title: String,
}

pub(in crate::metadata::tmdb) fn collect_tmdb_alternative_titles(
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
pub(in crate::metadata::tmdb) struct TmdbImagesRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) logos: Vec<TmdbImageEntryRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbImageEntryRaw {
    pub(in crate::metadata::tmdb) file_path: Option<String>,
    pub(in crate::metadata::tmdb) iso_639_1: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
    pub(in crate::metadata::tmdb) vote_count: Option<i32>,
}

/// Selects the best raster (non-SVG) clearlogo URL from TMDB `images.logos`, ranking
/// preferred language > English > language-neutral > other, then PNG over other raster formats,
/// then vote average and vote count.
pub(in crate::metadata::tmdb) fn select_best_tmdb_logo(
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
    best.and_then(|(_, _, _, _, fp)| {
        super::super::image_url(super::super::TMDB_IMAGE_BASE, Some(fp.to_string()))
    })
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbMovieDetailRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) title: String,
    #[serde(default)]
    pub(in crate::metadata::tmdb) original_title: Option<String>,
    pub(in crate::metadata::tmdb) release_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) status: Option<String>,
    pub(in crate::metadata::tmdb) original_language: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    pub(in crate::metadata::tmdb) runtime: Option<i32>,
    pub(in crate::metadata::tmdb) imdb_id: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
    pub(in crate::metadata::tmdb) vote_count: Option<i32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) popularity: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) production_companies: Vec<TmdbNamedEntity>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) videos: Option<TmdbVideosWrapper>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) release_dates: TmdbReleaseDatesWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) alternative_titles: TmdbMovieAlternativeTitlesWrapper,
    pub(in crate::metadata::tmdb) belongs_to_collection: Option<TmdbCollectionRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) credits: TmdbMovieCreditsRaw,
    #[serde(default)]
    pub(in crate::metadata::tmdb) images: Option<TmdbImagesRaw>,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbContentRatingsWrapper {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbContentRatingEntry>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbContentRatingEntry {
    pub(in crate::metadata::tmdb) iso_3166_1: String,
    pub(in crate::metadata::tmdb) rating: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbSeasonRaw {
    pub(in crate::metadata::tmdb) season_number: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) air_date: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbAirEpisodeRef {
    #[serde(default)]
    pub(in crate::metadata::tmdb) runtime: Option<i32>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbTvDetailRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: String,
    #[serde(default)]
    pub(in crate::metadata::tmdb) original_name: Option<String>,
    pub(in crate::metadata::tmdb) first_air_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) status: Option<String>,
    #[serde(rename = "type", default)]
    pub(in crate::metadata::tmdb) show_type: Option<String>,
    pub(in crate::metadata::tmdb) original_language: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) backdrop_path: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
    pub(in crate::metadata::tmdb) vote_count: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) episode_run_time: Vec<i32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) last_episode_to_air: Option<TmdbAirEpisodeRef>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) next_episode_to_air: Option<TmdbAirEpisodeRef>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) genres: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) networks: Vec<TmdbGenre>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) content_ratings: TmdbContentRatingsWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) alternative_titles: TmdbTvAlternativeTitlesWrapper,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) seasons: Vec<TmdbSeasonRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) created_by: Vec<TmdbTvCreatorRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) aggregate_credits: TmdbTvAggregateCreditsRaw,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) credits: TmdbMovieCreditsRaw,
    #[serde(default)]
    pub(in crate::metadata::tmdb) images: Option<TmdbImagesRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbSeasonDetailRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) episodes: Vec<TmdbEpisodeRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeRaw {
    pub(in crate::metadata::tmdb) season_number: Option<i32>,
    pub(in crate::metadata::tmdb) episode_number: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) air_date: Option<String>,
    pub(in crate::metadata::tmdb) runtime: Option<i32>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbFindResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) movie_results: Vec<TmdbMultiRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) tv_results: Vec<TmdbMultiRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeGroupsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbEpisodeGroupRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeGroupRaw {
    pub(in crate::metadata::tmdb) id: String,
    pub(in crate::metadata::tmdb) name: String,
    #[serde(default)]
    pub(in crate::metadata::tmdb) description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) episode_count: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) group_count: i32,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeGroupDetailRaw {
    pub(in crate::metadata::tmdb) id: String,
    pub(in crate::metadata::tmdb) name: String,
    #[serde(default)]
    pub(in crate::metadata::tmdb) description: Option<String>,
    #[serde(rename = "type", default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) group_type: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) groups: Vec<TmdbEpisodeGroupBucketRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeGroupBucketRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) order: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) episodes: Vec<TmdbEpisodeGroupItemRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbEpisodeGroupItemRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) order: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) episode_number: i32,
    #[serde(default)]
    pub(in crate::metadata::tmdb) name: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) overview: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) air_date: Option<String>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) runtime: Option<i32>,
}
