//! TMDB movie search, movie details, collection details, IMDb movie lookup, and movie credits.
//!
//! Owns `TmdbClient::search_movie`, `movie_details`, `collection_details`, and
//! `find_movie_by_imdb_id`. Does *not* own TV/episode endpoints (`tmdb::tv`) or discover/person
//! endpoints (`tmdb::discover`).
//! Invariant: uses `primary_release_year` (not `year`) when year-filtering movie searches so
//! regional/streaming re-releases do not pollute canonical matches.

use anyhow::{Result, bail};

use crate::metadata::ConditionalFetch;

use super::dto::{
    TmdbCollectionDetailRaw, TmdbCollectionDetails, TmdbCollectionPart, TmdbCreditPerson,
    TmdbMovieCreditsRaw, TmdbMovieDetailRaw, TmdbMovieDetails, TmdbPagedMovies, TmdbReleaseCountry,
    TmdbSearchResult, collect_tmdb_alternative_titles, select_best_tmdb_logo,
};
use super::{
    MAX_STORED_CAST, TMDB_BACKDROP_BASE, TMDB_IMAGE_BASE, TMDB_PROFILE_BASE, TmdbClient,
    compact_search_fallback, finalize_crew, image_url, is_valid_imdb_id, map_find_result,
    merge_compact_fallback, non_empty, non_empty_trimmed, normalize_compact_title,
    normalize_search_query, normalize_status, parse_year, push_curated_crew,
};

impl TmdbClient {
    async fn search_movie_raw(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchResult>> {
        let clean_query = normalize_search_query(query);
        if clean_query.is_empty() {
            return Ok(Vec::new());
        }
        let year_str = year.map(|y| y.to_string());
        let mut params = vec![
            ("language", self.preferences.language.as_str()),
            ("query", clean_query.as_str()),
        ];
        if self.preferences.include_adult {
            params.push(("include_adult", "true"));
        }
        if let Some(ref y) = year_str {
            // Use `primary_release_year` (not `year`, which matches regional/streaming re-releases)
            // and omit `region` so TMDB returns canonical primary release dates.
            params.push(("primary_release_year", y.as_str()));
        } else {
            params.push(("region", self.preferences.region.as_str()));
        }
        let data: TmdbPagedMovies = self
            .get_json("/search/movie", &params, "TMDB movie search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .map(|m| TmdbSearchResult {
                tmdb_id: m.id,
                title: m.title,
                original_title: non_empty_trimmed(m.original_title),
                year: parse_year(m.release_date.as_deref()),
                overview: non_empty(m.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, m.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, m.backdrop_path),
                vote_average: m.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            })
            .collect())
    }

    /// Searches TMDB movies by title (and optional primary release year), with compact-compound fallback.
    pub async fn search_movie(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchResult>> {
        let mut results = self.search_movie_raw(query, year).await?;
        if let Some(compact) = compact_search_fallback(query)
            && !results
                .iter()
                .any(|r| normalize_compact_title(&r.title).contains(&compact))
            && let Ok(extra) = self.search_movie_raw(&compact, year).await
            && !extra.is_empty()
        {
            results = merge_compact_fallback(results, extra, |r| r.tmdb_id);
        }
        Ok(results)
    }

    /// Fetches full TMDB movie details including external IDs, release dates, certifications,
    /// alternative titles, collection link, and curated cast/crew credits.
    pub async fn movie_details(&self, tmdb_id: i32) -> Result<TmdbMovieDetails> {
        match self.movie_details_conditional(tmdb_id, None).await? {
            ConditionalFetch::Modified { value, .. } => Ok(value),
            ConditionalFetch::NotModified => {
                bail!("TMDB /movie/{tmdb_id} returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches TMDB movie details with optional `If-None-Match` (`ETag`) revalidation.
    pub async fn movie_details_conditional(
        &self,
        tmdb_id: i32,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<TmdbMovieDetails>> {
        if tmdb_id <= 0 {
            bail!("Invalid TMDB movie ID {tmdb_id}");
        }
        let path = format!("/movie/{tmdb_id}");
        let img_lang = self.include_image_language_param();
        let params: Vec<(&str, &str)> = if self.is_relay() {
            // Keep relay query string canonical so edge allowlists & Tier-0 caching stay untouched.
            vec![
                (
                    "append_to_response",
                    "alternative_titles,credits,external_ids,release_dates",
                ),
                ("language", self.preferences.language.as_str()),
            ]
        } else {
            vec![
                (
                    "append_to_response",
                    "alternative_titles,credits,external_ids,images,release_dates,videos",
                ),
                ("include_image_language", img_lang.as_str()),
                ("language", self.preferences.language.as_str()),
            ]
        };
        let raw_fetch: ConditionalFetch<TmdbMovieDetailRaw> = self
            .get_json_conditional(&path, &params, if_none_match, "TMDB movie details failed")
            .await?;
        let ConditionalFetch::Modified { value: raw, etag } = raw_fetch else {
            return Ok(ConditionalFetch::NotModified);
        };

        let extract_movie_cert = |c: &TmdbReleaseCountry| {
            c.release_dates
                .iter()
                .filter_map(|r| r.certification.as_deref())
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(str::to_string)
        };
        let content_rating = raw
            .release_dates
            .results
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&self.preferences.region))
            .and_then(extract_movie_cert)
            .or_else(|| {
                raw.release_dates
                    .results
                    .iter()
                    .find(|c| c.iso_3166_1 == "US")
                    .and_then(extract_movie_cert)
            })
            .or_else(|| raw.release_dates.results.iter().find_map(extract_movie_cert));

        // Filter whitespace/empty BEFORE .or_else() so `external_ids.imdb_id: ""` falls back cleanly.
        let imdb_id = non_empty_trimmed(raw.external_ids.imdb_id)
            .or_else(|| non_empty_trimmed(raw.imdb_id));

        let mut in_cinemas_date: Option<String> = None;
        let mut digital_release_date: Option<String> = None;
        let mut physical_release_date: Option<String> = None;

        for country in &raw.release_dates.results {
            for entry in &country.release_dates {
                let Some(date_str) = entry
                    .release_date
                    .as_deref()
                    .and_then(|d| d.get(0..10))
                    .filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
                else {
                    continue;
                };
                match entry.release_type {
                    Some(2 | 3)
                        if in_cinemas_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        in_cinemas_date = Some(date_str.to_string());
                    }
                    Some(4)
                        if digital_release_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        digital_release_date = Some(date_str.to_string());
                    }
                    Some(5)
                        if physical_release_date
                            .as_deref()
                            .is_none_or(|cur| date_str < cur) =>
                    {
                        physical_release_date = Some(date_str.to_string());
                    }
                    _ => {}
                }
            }
        }
        if in_cinemas_date.is_none() {
            in_cinemas_date = raw
                .release_date
                .as_deref()
                .and_then(|d| d.get(0..10))
                .filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
                .map(str::to_string);
        }

        let credits = extract_movie_credits(raw.credits);
        let alternative_titles = collect_tmdb_alternative_titles(
            &raw.alternative_titles.titles,
            &self.preferences.region,
            &raw.title,
        );

        let studio = raw
            .production_companies
            .iter()
            .map(|c| c.name.trim())
            .find(|s| !s.is_empty())
            .map(str::to_string);
        let popularity = raw.popularity.filter(|&p| p.is_finite() && p >= 0.0);
        let youtube_trailer_id = raw.videos.as_ref().and_then(|w| {
            let mut best: Option<(bool, &str)> = None;
            for v in &w.results {
                let is_yt = v
                    .site
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case("YouTube"));
                let is_trailer = v
                    .video_type
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case("Trailer"));
                if !is_yt || !is_trailer {
                    continue;
                }
                let Some(key) = v.key.as_deref().map(str::trim) else {
                    continue;
                };
                if key.is_empty()
                    || key.len() > 32
                    || !key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                {
                    continue;
                }
                if best.is_none_or(|(prev_off, _)| v.official && !prev_off) {
                    best = Some((v.official, key));
                }
            }
            best.map(|(_, k)| k.to_string())
        });

        let clearlogo_url = select_best_tmdb_logo(raw.images.as_ref(), &self.preferences.language);
        Ok(ConditionalFetch::Modified {
            value: TmdbMovieDetails {
                tmdb_id: raw.id,
                imdb_id,
                title: raw.title,
                original_title: non_empty_trimmed(raw.original_title),
                year: parse_year(raw.release_date.as_deref()),
                overview: non_empty(raw.overview),
                status: normalize_status(raw.status.as_deref()),
                poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
                clearlogo_url,
                runtime_mins: raw.runtime.filter(|&r| r > 0),
                genres: raw.genres.into_iter().map(|g| g.name).collect(),
                content_rating,
                vote_average: raw
                    .vote_average
                    .filter(|&v| v.is_finite() && v > 0.0 && v <= 10.0),
                vote_count: raw.vote_count.filter(|&c| c >= 0),
                original_language: non_empty_trimmed(raw.original_language)
                    .map(|s| s.to_ascii_lowercase()),
                in_cinemas_date,
                digital_release_date,
                physical_release_date,
                studio,
                popularity,
                youtube_trailer_id,
                collection_tmdb_id: raw.belongs_to_collection.as_ref().map(|c| c.id),
                collection_name: raw.belongs_to_collection.map(|c| c.name),
                alternative_titles,
                credits,
            },
            etag,
        })
    }

    /// Fetches TMDB movie collection details with parts sorted chronologically by year then title.
    pub async fn collection_details(
        &self,
        collection_tmdb_id: i32,
    ) -> Result<TmdbCollectionDetails> {
        if collection_tmdb_id <= 0 {
            bail!("Invalid TMDB collection ID {collection_tmdb_id}");
        }
        let path = format!("/collection/{collection_tmdb_id}");
        let params = [("language", self.preferences.language.as_str())];
        let raw: TmdbCollectionDetailRaw = self
            .get_json(&path, &params, "TMDB collection details failed")
            .await?;

        let mut parts: Vec<TmdbCollectionPart> = raw
            .parts
            .into_iter()
            .map(|p| TmdbCollectionPart {
                tmdb_id: p.id,
                title: p.title,
                year: parse_year(p.release_date.as_deref()),
                overview: non_empty(p.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, p.poster_path),
                release_date: non_empty(p.release_date),
            })
            .collect();
        parts.sort_by(|a, b| {
            a.year
                .unwrap_or(9999)
                .cmp(&b.year.unwrap_or(9999))
                .then_with(|| a.title.cmp(&b.title))
        });

        Ok(TmdbCollectionDetails {
            tmdb_id: raw.id,
            title: raw.name,
            overview: non_empty(raw.overview),
            poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
            backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
            parts,
        })
    }

    /// Resolves a TMDB movie from an IMDb ID (`tt...`), returning `None` if not found or invalid.
    pub async fn find_movie_by_imdb_id(&self, imdb_id: &str) -> Result<Option<TmdbSearchResult>> {
        let clean = imdb_id.trim();
        if !is_valid_imdb_id(clean) {
            return Ok(None);
        }
        let Some(raw) = self
            .find_by_external_id_raw(clean, "imdb_id", "TMDB find movie by IMDb ID failed")
            .await?
        else {
            return Ok(None);
        };
        Ok(raw
            .movie_results
            .into_iter()
            .next()
            .map(|r| map_find_result(r, false)))
    }
}

fn extract_movie_credits(raw: TmdbMovieCreditsRaw) -> Vec<TmdbCreditPerson> {
    let mut cast_raw = raw.cast;
    cast_raw.sort_by_key(|c| c.order.unwrap_or(i32::MAX));

    let mut out = Vec::new();
    let mut seen_cast = std::collections::HashSet::new();
    let mut cast_order = 0i32;
    for c in cast_raw {
        if c.id <= 0 || !seen_cast.insert(c.id) {
            continue;
        }
        let Some(name) = non_empty_trimmed(c.name) else {
            continue;
        };
        out.push(TmdbCreditPerson {
            tmdb_id: c.id,
            name,
            credit_type: "cast".to_string(),
            department: non_empty_trimmed(c.known_for_department)
                .or_else(|| Some("Acting".to_string())),
            job: None,
            character_name: non_empty_trimmed(c.character),
            profile_url: image_url(TMDB_PROFILE_BASE, c.profile_path),
            billing_order: cast_order,
        });
        cast_order += 1;
        if cast_order as usize >= MAX_STORED_CAST {
            break;
        }
    }

    let mut crew_acc = Vec::new();
    for c in raw.crew {
        if let Some(job) = c.job.as_deref() {
            let _ = c.department;
            push_curated_crew(&mut crew_acc, c.id, c.name, c.profile_path, job);
        }
    }
    out.extend(finalize_crew(crew_acc));
    out
}
