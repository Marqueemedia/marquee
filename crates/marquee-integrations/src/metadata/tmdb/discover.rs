//! TMDB multi-search, discover shelves, recommendations, and person search/details.
//!
//! Owns `TmdbClient::search_multi`, `fetch_discover_shelf`, `fetch_recommendations`,
//! `search_person`, and `person_details`. Does *not* own movie (`tmdb::movies`) or TV
//! (`tmdb::tv`) detail endpoints.
//! Invariant: `fetch_recommendations` and `person_details` treat HTTP 404 as empty/`None`.

use anyhow::{Result, bail};
use marquee_domain::MediaType;

use super::dto::{
    TmdbDiscoverEntry, TmdbDiscoverPaged, TmdbDiscoverRaw, TmdbMultiSearchResult, TmdbPagedMulti,
    TmdbPagedPeople, TmdbPersonCombinedCreditsRaw, TmdbPersonCreditEntry, TmdbPersonDetailRaw,
    TmdbPersonDetails, TmdbPersonSearchResult,
};
use super::{
    TMDB_BACKDROP_BASE, TMDB_IMAGE_BASE, TMDB_PROFILE_BASE, TmdbClient, compact_search_fallback,
    image_url, merge_compact_fallback, non_empty, non_empty_trimmed, normalize_compact_title,
    normalize_search_query, parse_year,
};

impl TmdbClient {
    async fn search_multi_raw(&self, query: &str) -> Result<Vec<TmdbMultiSearchResult>> {
        let clean_query = normalize_search_query(query);
        let mut params = vec![
            ("language", self.preferences.language.as_str()),
            ("query", clean_query.as_str()),
        ];
        if self.preferences.include_adult {
            params.push(("include_adult", "true"));
        }
        let data: TmdbPagedMulti = self
            .get_json("/search/multi", &params, "TMDB multi search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|item| {
                let media_type = match item.media_type.as_deref() {
                    Some("movie") => "movies",
                    Some("tv") => "tv",
                    _ => return None,
                };
                let title = match media_type {
                    "movies" => non_empty_trimmed(item.title)
                        .or_else(|| non_empty_trimmed(item.name))?,
                    _ => non_empty_trimmed(item.name)
                        .or_else(|| non_empty_trimmed(item.title))?,
                };
                let date = match media_type {
                    "movies" => item.release_date.as_deref(),
                    _ => item.first_air_date.as_deref(),
                };
                Some(TmdbMultiSearchResult {
                    tmdb_id: item.id,
                    media_type: media_type.to_string(),
                    title,
                    year: parse_year(date),
                    overview: non_empty(item.overview),
                    poster_url: image_url(TMDB_IMAGE_BASE, item.poster_path),
                    backdrop_url: image_url(TMDB_BACKDROP_BASE, item.backdrop_path),
                    vote_average: item.vote_average.filter(|&v| v.is_finite() && v > 0.0),
                })
            })
            .collect())
    }

    /// Searches across both TMDB movies and TV shows, with compact-compound query fallback.
    pub async fn search_multi(&self, query: &str) -> Result<Vec<TmdbMultiSearchResult>> {
        let mut results = self.search_multi_raw(query).await?;
        if let Some(compact) = compact_search_fallback(query)
            && !results
                .iter()
                .any(|r| normalize_compact_title(&r.title).contains(&compact))
            && let Ok(extra) = self.search_multi_raw(&compact).await
            && !extra.is_empty()
        {
            results =
                merge_compact_fallback(results, extra, |r| (r.media_type.clone(), r.tmdb_id));
        }
        Ok(results)
    }

    /// Fetches a paginated built-in Discover shelf (`trending`, `digital`, `theaters`, `physical`, `upcoming`, `tv`).
    pub async fn fetch_discover_shelf(
        &self,
        shelf: &str,
        page: u32,
    ) -> Result<Vec<TmdbDiscoverEntry>> {
        let today = chrono::Utc::now().date_naive();
        let page_num = page.clamp(1, 100);
        let page_str = page_num.to_string();

        let (path, default_mt, supports_region, supports_include_adult, extra_params): (
            &str,
            &str,
            bool,
            bool,
            Vec<(&str, String)>,
        ) = match shelf {
            "trending" => ("/trending/all/week", "movies", false, false, vec![]),
            "digital" => (
                "/discover/movie",
                "movies",
                true,
                true,
                vec![
                    ("with_release_type", "4".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(90))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "20".to_string()),
                ],
            ),
            "theaters" => (
                "/discover/movie",
                "movies",
                true,
                true,
                vec![
                    ("with_release_type", "2|3".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(60))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "15".to_string()),
                ],
            ),
            "physical" => (
                "/discover/movie",
                "movies",
                true,
                true,
                vec![
                    ("with_release_type", "5".to_string()),
                    ("release_date.lte", today.format("%Y-%m-%d").to_string()),
                    (
                        "release_date.gte",
                        (today - chrono::Duration::days(120))
                            .format("%Y-%m-%d")
                            .to_string(),
                    ),
                    ("sort_by", "popularity.desc".to_string()),
                    ("vote_count.gte", "20".to_string()),
                ],
            ),
            "upcoming" => ("/movie/upcoming", "movies", true, false, vec![]),
            "tv" => ("/trending/tv/week", "tv", false, false, vec![]),
            _ => ("/trending/all/week", "movies", false, false, vec![]),
        };

        // Only send query parameters documented for each TMDB route, omitting defaults (`page=1`,
        // `include_adult=false`), so caching relays share canonical Cloudflare Tier-0 keys.
        let mut params: Vec<(&str, &str)> = vec![("language", self.preferences.language.as_str())];
        if page_num > 1 {
            params.push(("page", page_str.as_str()));
        }
        if supports_region {
            params.push(("region", self.preferences.region.as_str()));
        }
        if supports_include_adult && self.preferences.include_adult {
            params.push(("include_adult", "true"));
        }
        for (k, v) in &extra_params {
            params.push((*k, v.as_str()));
        }

        let data: TmdbDiscoverPaged = self
            .get_json(path, &params, &format!("TMDB discover shelf '{shelf}' failed"))
            .await?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|r| map_discover_raw(r, default_mt))
            .collect())
    }

    /// Fetches TMDB title recommendations for a movie or TV series, treating 404 as empty.
    pub async fn fetch_recommendations(
        &self,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<Vec<TmdbDiscoverEntry>> {
        if tmdb_id <= 0 {
            return Ok(Vec::new());
        }
        let (kind, default_mt) = match media_type {
            MediaType::Movie => ("movie", "movies"),
            MediaType::Series | MediaType::Anime => ("tv", "tv"),
        };
        let path = format!("/{kind}/{tmdb_id}/recommendations");
        let params = [("language", self.preferences.language.as_str())];
        let Some(data) = self
            .get_json_opt::<TmdbDiscoverPaged>(
                &path,
                &params,
                &format!("TMDB recommendations for {kind}/{tmdb_id} failed"),
            )
            .await?
        else {
            return Ok(Vec::new());
        };

        Ok(data
            .results
            .into_iter()
            .filter_map(|r| map_discover_raw(r, default_mt))
            .collect())
    }

    /// Searches TMDB people (actors, directors, writers, etc.) by name.
    pub async fn search_person(&self, query: &str) -> Result<Vec<TmdbPersonSearchResult>> {
        let clean_query = normalize_search_query(query);
        let mut params = vec![
            ("language", self.preferences.language.as_str()),
            ("query", clean_query.as_str()),
        ];
        if self.preferences.include_adult {
            params.push(("include_adult", "true"));
        }
        let data: TmdbPagedPeople = self
            .get_json("/search/person", &params, "TMDB person search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .filter_map(|p| {
                if p.id <= 0 {
                    return None;
                }
                let name = non_empty_trimmed(p.name)?;
                let known_for_titles: Vec<String> = p
                    .known_for
                    .into_iter()
                    .filter_map(|k| non_empty_trimmed(k.title).or_else(|| non_empty_trimmed(k.name)))
                    .take(3)
                    .collect();
                Some(TmdbPersonSearchResult {
                    tmdb_id: p.id,
                    name,
                    profile_url: image_url(TMDB_PROFILE_BASE, p.profile_path),
                    known_for_department: non_empty_trimmed(p.known_for_department),
                    popularity: if p.popularity.is_finite() {
                        p.popularity
                    } else {
                        0.0
                    },
                    known_for_titles,
                })
            })
            .collect())
    }

    /// Fetches TMDB person biography, external IDs, and deduplicated combined filmography credits.
    pub async fn person_details(&self, tmdb_id: i32) -> Result<Option<TmdbPersonDetails>> {
        if tmdb_id <= 0 {
            bail!("Invalid TMDB person ID {tmdb_id}");
        }
        let path = format!("/person/{tmdb_id}");
        let params = [
            ("append_to_response", "combined_credits,external_ids"),
            ("language", self.preferences.language.as_str()),
        ];
        let Some(raw) = self
            .get_json_opt::<TmdbPersonDetailRaw>(&path, &params, "TMDB person details failed")
            .await?
        else {
            return Ok(None);
        };

        let Some(name) = non_empty_trimmed(raw.name) else {
            return Ok(None);
        };
        let imdb_id = non_empty_trimmed(raw.external_ids.imdb_id)
            .or_else(|| non_empty_trimmed(raw.imdb_id));

        let credits = map_person_combined_credits(raw.combined_credits);

        Ok(Some(TmdbPersonDetails {
            tmdb_id: raw.id,
            imdb_id,
            name,
            biography: non_empty_trimmed(raw.biography),
            birthday: non_empty_trimmed(raw.birthday),
            deathday: non_empty_trimmed(raw.deathday),
            place_of_birth: non_empty_trimmed(raw.place_of_birth),
            known_for_department: non_empty_trimmed(raw.known_for_department),
            profile_url: image_url(TMDB_PROFILE_BASE, raw.profile_path),
            popularity: if raw.popularity.is_finite() {
                raw.popularity
            } else {
                0.0
            },
            credits,
        }))
    }
}

fn map_discover_raw(raw: TmdbDiscoverRaw, default_media_type: &str) -> Option<TmdbDiscoverEntry> {
    let mt = match raw.media_type.as_deref() {
        Some("movie") => "movies",
        Some("tv") => "tv",
        Some("person") => return None,
        _ => default_media_type,
    };
    let title = non_empty_trimmed(raw.title).or_else(|| non_empty_trimmed(raw.name))?;
    let release_date =
        non_empty_trimmed(raw.release_date).or_else(|| non_empty_trimmed(raw.first_air_date));
    let year = parse_year(release_date.as_deref());
    Some(TmdbDiscoverEntry {
        tmdb_id: raw.id,
        media_type: mt.to_string(),
        title,
        year,
        release_date,
        overview: non_empty_trimmed(raw.overview),
        poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
        backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
        vote_average: raw.vote_average.filter(|&v| v.is_finite() && v > 0.0),
        popularity: if raw.popularity.is_finite() {
            raw.popularity
        } else {
            0.0
        },
    })
}

fn map_person_combined_credits(raw: TmdbPersonCombinedCreditsRaw) -> Vec<TmdbPersonCreditEntry> {
    let mut out: Vec<TmdbPersonCreditEntry> = Vec::new();
    let mut seen_cast: std::collections::HashSet<(String, i32)> = std::collections::HashSet::new();

    for c in raw.cast {
        if c.id <= 0 {
            continue;
        }
        let media_type = match c.media_type.as_deref() {
            Some("movie") => "movie",
            Some("tv") => "series",
            _ => continue,
        };
        let Some(title) = (match media_type {
            "movie" => non_empty_trimmed(c.title).or_else(|| non_empty_trimmed(c.name)),
            _ => non_empty_trimmed(c.name).or_else(|| non_empty_trimmed(c.title)),
        }) else {
            continue;
        };
        if !seen_cast.insert((media_type.to_string(), c.id)) {
            continue;
        }
        let release_date =
            non_empty_trimmed(c.release_date).or_else(|| non_empty_trimmed(c.first_air_date));
        let year = parse_year(release_date.as_deref());
        out.push(TmdbPersonCreditEntry {
            tmdb_id: c.id,
            media_type: media_type.to_string(),
            title,
            year,
            release_date,
            overview: non_empty_trimmed(c.overview),
            poster_url: image_url(TMDB_IMAGE_BASE, c.poster_path),
            credit_type: "cast".to_string(),
            character_name: non_empty_trimmed(c.character),
            department: Some("Acting".to_string()),
            job: None,
            vote_average: c.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            popularity: if c.popularity.is_finite() {
                c.popularity
            } else {
                0.0
            },
        });
    }

    // Deduplicate crew entries per (media_type, tmdb_id), merging multiple jobs (e.g. "Director · Writer")
    let mut crew_index: std::collections::HashMap<(String, i32), usize> =
        std::collections::HashMap::new();
    for c in raw.crew {
        if c.id <= 0 {
            continue;
        }
        let media_type = match c.media_type.as_deref() {
            Some("movie") => "movie",
            Some("tv") => "series",
            _ => continue,
        };
        let Some(title) = (match media_type {
            "movie" => non_empty_trimmed(c.title).or_else(|| non_empty_trimmed(c.name)),
            _ => non_empty_trimmed(c.name).or_else(|| non_empty_trimmed(c.title)),
        }) else {
            continue;
        };
        let key = (media_type.to_string(), c.id);
        let job = non_empty_trimmed(c.job);
        if let Some(&idx) = crew_index.get(&key) {
            if let Some(new_job) = job {
                let entry = &mut out[idx];
                match entry.job.as_mut() {
                    Some(existing_job) => {
                        if !existing_job
                            .split(" · ")
                            .any(|j| j.eq_ignore_ascii_case(&new_job))
                        {
                            existing_job.push_str(" · ");
                            existing_job.push_str(&new_job);
                        }
                    }
                    None => entry.job = Some(new_job),
                }
            }
            continue;
        }
        let release_date =
            non_empty_trimmed(c.release_date).or_else(|| non_empty_trimmed(c.first_air_date));
        let year = parse_year(release_date.as_deref());
        let idx = out.len();
        crew_index.insert(key, idx);
        out.push(TmdbPersonCreditEntry {
            tmdb_id: c.id,
            media_type: media_type.to_string(),
            title,
            year,
            release_date,
            overview: non_empty_trimmed(c.overview),
            poster_url: image_url(TMDB_IMAGE_BASE, c.poster_path),
            credit_type: "crew".to_string(),
            character_name: None,
            department: non_empty_trimmed(c.department),
            job,
            vote_average: c.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            popularity: if c.popularity.is_finite() {
                c.popularity
            } else {
                0.0
            },
        });
    }

    out
}
