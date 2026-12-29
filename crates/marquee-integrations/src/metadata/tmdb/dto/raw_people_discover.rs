//! Internal TMDB raw JSON wire structs for people search/credits, discover, and list endpoints.
//!
//! Owns raw serde wire types for `/person/*`, `/discover/*`, and `/list/*` responses. Does *not*
//! own public `Tmdb*` output DTOs (`dto::mod`) or movie/TV raw structs (`dto::raw_media`).
//! Invariant: nullable TMDB arrays/objects use `deserialize_null_default`.

use serde::Deserialize;

use crate::metadata::deserialize_null_default;

use super::raw_media::TmdbExternalIds;

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPagedPeople {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbPersonSearchRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPersonSearchRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
    pub(in crate::metadata::tmdb) known_for_department: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) popularity: f64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) known_for: Vec<TmdbPersonKnownForRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPersonKnownForRaw {
    pub(in crate::metadata::tmdb) title: Option<String>,
    pub(in crate::metadata::tmdb) name: Option<String>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPersonDetailRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) biography: Option<String>,
    pub(in crate::metadata::tmdb) birthday: Option<String>,
    pub(in crate::metadata::tmdb) deathday: Option<String>,
    pub(in crate::metadata::tmdb) place_of_birth: Option<String>,
    pub(in crate::metadata::tmdb) known_for_department: Option<String>,
    pub(in crate::metadata::tmdb) profile_path: Option<String>,
    pub(in crate::metadata::tmdb) imdb_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) popularity: f64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) external_ids: TmdbExternalIds,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) combined_credits: TmdbPersonCombinedCreditsRaw,
}

#[derive(Default, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPersonCombinedCreditsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) cast: Vec<TmdbPersonCreditRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) crew: Vec<TmdbPersonCreditRaw>,
}

#[derive(Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbPersonCreditRaw {
    pub(in crate::metadata::tmdb) id: i32,
    pub(in crate::metadata::tmdb) media_type: Option<String>,
    pub(in crate::metadata::tmdb) title: Option<String>,
    pub(in crate::metadata::tmdb) name: Option<String>,
    pub(in crate::metadata::tmdb) release_date: Option<String>,
    pub(in crate::metadata::tmdb) first_air_date: Option<String>,
    pub(in crate::metadata::tmdb) overview: Option<String>,
    pub(in crate::metadata::tmdb) poster_path: Option<String>,
    pub(in crate::metadata::tmdb) character: Option<String>,
    pub(in crate::metadata::tmdb) department: Option<String>,
    pub(in crate::metadata::tmdb) job: Option<String>,
    pub(in crate::metadata::tmdb) vote_average: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) popularity: f64,
}

#[derive(Debug, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbDiscoverPaged {
    #[serde(default)]
    pub(in crate::metadata::tmdb) page: Option<u32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) total_pages: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) results: Vec<TmdbDiscoverRaw>,
}

#[derive(Debug, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbListPageRaw {
    #[serde(default)]
    pub(in crate::metadata::tmdb) page: Option<u32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) total_pages: Option<u32>,
    #[serde(default)]
    pub(in crate::metadata::tmdb) item_count: Option<u32>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) items: Vec<TmdbDiscoverRaw>,
}

#[derive(Debug, Deserialize)]
pub(in crate::metadata::tmdb) struct TmdbDiscoverRaw {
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
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub(in crate::metadata::tmdb) popularity: f64,
}
