//! TMDB TV search, series details, season episodes, episode groups, TV external-ID lookups, and TV credits.
//!
//! Owns `TmdbClient::search_tv`, `tv_details`, `tv_season_episodes`, `find_tv_by_tvdb_id`,
//! `find_tv_by_imdb_id`, `tv_episode_groups`, and `tv_episode_group_details`.
//! Does *not* own movie endpoints (`tmdb::movies`) or discover/person endpoints (`tmdb::discover`).
//! Invariant: `tv_season_episodes` treats HTTP 404 as an empty episode list (`Ok(Vec::new())`).

use anyhow::{Result, bail};

use crate::metadata::ConditionalFetch;

use super::dto::{
    TmdbCreditPerson, TmdbEpisodeGroupDetailRaw, TmdbEpisodeGroupDetails, TmdbEpisodeGroupItemRaw,
    TmdbEpisodeGroupSeason, TmdbEpisodeGroupSummary, TmdbEpisodeGroupsResponse, TmdbEpisodeSummary,
    TmdbMovieCreditsRaw, TmdbPagedTv, TmdbSearchResult, TmdbSeasonDetailRaw, TmdbSeasonSummary,
    TmdbTvAggregateCreditsRaw, TmdbTvCreatorRaw, TmdbTvDetailRaw, TmdbTvDetails,
    collect_tmdb_alternative_titles, episode_group_type_label, select_best_tmdb_logo,
};
use super::{
    MAX_STORED_CAST, TMDB_BACKDROP_BASE, TMDB_IMAGE_BASE, TMDB_PROFILE_BASE, TmdbClient,
    compact_search_fallback, finalize_crew, image_url, is_valid_imdb_id, map_find_result,
    merge_compact_fallback, non_empty, non_empty_trimmed, normalize_compact_title,
    normalize_search_query, normalize_status, parse_year, push_curated_crew,
};

impl TmdbClient {
    async fn search_tv_raw(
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
            params.push(("first_air_date_year", y.as_str()));
        }
        let data: TmdbPagedTv = self
            .get_json("/search/tv", &params, "TMDB TV search failed")
            .await?;

        Ok(data
            .results
            .into_iter()
            .map(|t| TmdbSearchResult {
                tmdb_id: t.id,
                title: t.name,
                original_title: non_empty_trimmed(t.original_name),
                year: parse_year(t.first_air_date.as_deref()),
                overview: non_empty(t.overview),
                poster_url: image_url(TMDB_IMAGE_BASE, t.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, t.backdrop_path),
                vote_average: t.vote_average.filter(|&v| v.is_finite() && v > 0.0),
            })
            .collect())
    }

    /// Searches TMDB TV shows by title (and optional first-air year), with compact-compound fallback.
    pub async fn search_tv(
        &self,
        query: &str,
        year: Option<i32>,
    ) -> Result<Vec<TmdbSearchResult>> {
        let mut results = self.search_tv_raw(query, year).await?;
        if let Some(compact) = compact_search_fallback(query)
            && !results
                .iter()
                .any(|r| normalize_compact_title(&r.title).contains(&compact))
            && let Ok(extra) = self.search_tv_raw(&compact, year).await
            && !extra.is_empty()
        {
            results = merge_compact_fallback(results, extra, |r| r.tmdb_id);
        }
        Ok(results)
    }

    /// Fetches full TMDB TV series details including external IDs, content ratings, seasons,
    /// alternative titles, and aggregate cast/crew credits.
    pub async fn tv_details(&self, tmdb_id: i32) -> Result<TmdbTvDetails> {
        match self.tv_details_conditional(tmdb_id, None).await? {
            ConditionalFetch::Modified { value, .. } => Ok(value),
            ConditionalFetch::NotModified => {
                bail!("TMDB /tv/{tmdb_id} returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches TMDB TV series details with optional `If-None-Match` (`ETag`) revalidation.
    pub async fn tv_details_conditional(
        &self,
        tmdb_id: i32,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<TmdbTvDetails>> {
        if tmdb_id <= 0 {
            bail!("Invalid TMDB TV ID {tmdb_id}");
        }
        let path = format!("/tv/{tmdb_id}");
        let img_lang = self.include_image_language_param();
        let params: Vec<(&str, &str)> = if self.is_relay() {
            // Keep relay query string canonical so edge allowlists & Tier-0 caching stay untouched.
            vec![
                (
                    "append_to_response",
                    "aggregate_credits,alternative_titles,content_ratings,external_ids",
                ),
                ("language", self.preferences.language.as_str()),
            ]
        } else {
            vec![
                (
                    "append_to_response",
                    "aggregate_credits,alternative_titles,content_ratings,external_ids,images",
                ),
                ("include_image_language", img_lang.as_str()),
                ("language", self.preferences.language.as_str()),
            ]
        };
        let raw_fetch: ConditionalFetch<TmdbTvDetailRaw> = self
            .get_json_conditional(&path, &params, if_none_match, "TMDB TV details failed")
            .await?;
        let ConditionalFetch::Modified { value: raw, etag } = raw_fetch else {
            return Ok(ConditionalFetch::NotModified);
        };

        let content_rating = raw
            .content_ratings
            .results
            .iter()
            .find(|c| c.iso_3166_1.eq_ignore_ascii_case(&self.preferences.region))
            .and_then(|c| c.rating.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                raw.content_ratings
                    .results
                    .iter()
                    .find(|c| c.iso_3166_1 == "US")
                    .and_then(|c| c.rating.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                raw.content_ratings
                    .results
                    .iter()
                    .filter_map(|c| c.rating.as_deref())
                    .map(str::trim)
                    .find(|s| !s.is_empty())
                    .map(str::to_string)
            });

        let credits = extract_tv_credits(raw.created_by, raw.aggregate_credits, raw.credits);
        let alternative_titles = collect_tmdb_alternative_titles(
            &raw.alternative_titles.results,
            &self.preferences.region,
            &raw.name,
        );

        let clearlogo_url = select_best_tmdb_logo(raw.images.as_ref(), &self.preferences.language);
        Ok(ConditionalFetch::Modified {
            value: TmdbTvDetails {
                tmdb_id: raw.id,
                tvdb_id: raw.external_ids.tvdb_id.filter(|&id| id > 0),
                imdb_id: non_empty_trimmed(raw.external_ids.imdb_id),
                title: raw.name,
                original_name: non_empty_trimmed(raw.original_name),
                year: parse_year(raw.first_air_date.as_deref()),
                overview: non_empty(raw.overview),
                status: normalize_status(raw.status.as_deref()),
                poster_url: image_url(TMDB_IMAGE_BASE, raw.poster_path),
                backdrop_url: image_url(TMDB_BACKDROP_BASE, raw.backdrop_path),
                clearlogo_url,
                runtime_mins: raw
                    .episode_run_time
                    .into_iter()
                    .find(|&r| r > 0)
                    .or_else(|| {
                        raw.last_episode_to_air
                            .and_then(|e| e.runtime)
                            .filter(|&r| r > 0)
                    })
                    .or_else(|| {
                        raw.next_episode_to_air
                            .and_then(|e| e.runtime)
                            .filter(|&r| r > 0)
                    }),
                genres: raw.genres.into_iter().map(|g| g.name).collect(),
                content_rating,
                vote_average: raw
                    .vote_average
                    .filter(|&v| v.is_finite() && v > 0.0 && v <= 10.0),
                vote_count: raw.vote_count.filter(|&c| c >= 0),
                original_language: non_empty_trimmed(raw.original_language)
                    .map(|s| s.to_ascii_lowercase()),
                network_name: raw
                    .networks
                    .into_iter()
                    .find_map(|n| non_empty_trimmed(Some(n.name))),
                show_type: non_empty_trimmed(raw.show_type),
                alternative_titles,
                seasons: raw
                    .seasons
                    .into_iter()
                    .map(|s| TmdbSeasonSummary {
                        season_number: s.season_number,
                        name: non_empty(s.name),
                        overview: non_empty(s.overview),
                        poster_url: image_url(TMDB_IMAGE_BASE, s.poster_path),
                        air_date: non_empty(s.air_date),
                    })
                    .collect(),
                credits,
            },
            etag,
        })
    }

    /// Fetches all episodes for `(tmdb_id, season_number)`, treating HTTP 404 as an empty list.
    pub async fn tv_season_episodes(
        &self,
        tmdb_id: i32,
        season_number: i32,
    ) -> Result<Vec<TmdbEpisodeSummary>> {
        if tmdb_id <= 0 || season_number < 0 {
            bail!("Invalid TMDB season lookup ({tmdb_id}, S{season_number})");
        }
        let path = format!("/tv/{tmdb_id}/season/{season_number}");
        let params = [("language", self.preferences.language.as_str())];
        let Some(raw) = self
            .get_json_opt::<TmdbSeasonDetailRaw>(&path, &params, "TMDB season episodes failed")
            .await?
        else {
            return Ok(Vec::new());
        };

        Ok(raw
            .episodes
            .into_iter()
            .map(|e| TmdbEpisodeSummary {
                season_number: e.season_number.unwrap_or(season_number),
                episode_number: e.episode_number,
                title: non_empty(e.name),
                overview: non_empty(e.overview),
                air_date: non_empty(e.air_date),
                runtime_mins: e.runtime.filter(|&r| r > 0),
            })
            .collect())
    }

    /// Resolves a TMDB TV series from a TVDB numeric ID, returning `None` if not found.
    pub async fn find_tv_by_tvdb_id(&self, tvdb_id: i32) -> Result<Option<TmdbSearchResult>> {
        if tvdb_id <= 0 {
            return Ok(None);
        }
        let id_str = tvdb_id.to_string();
        let Some(raw) = self
            .find_by_external_id_raw(&id_str, "tvdb_id", "TMDB find by TVDB ID failed")
            .await?
        else {
            return Ok(None);
        };
        Ok(raw
            .tv_results
            .into_iter()
            .next()
            .map(|r| map_find_result(r, true)))
    }

    /// Resolves a TMDB TV series from an IMDb ID (`tt...`), returning `None` if not found or invalid.
    pub async fn find_tv_by_imdb_id(&self, imdb_id: &str) -> Result<Option<TmdbSearchResult>> {
        let clean = imdb_id.trim();
        if !is_valid_imdb_id(clean) {
            return Ok(None);
        }
        let Some(raw) = self
            .find_by_external_id_raw(clean, "imdb_id", "TMDB find TV by IMDb ID failed")
            .await?
        else {
            return Ok(None);
        };
        Ok(raw
            .tv_results
            .into_iter()
            .next()
            .map(|r| map_find_result(r, true)))
    }

    /// Lists custom TMDB episode groups available for `tmdb_id`.
    pub async fn tv_episode_groups(&self, tmdb_id: i32) -> Result<Vec<TmdbEpisodeGroupSummary>> {
        if tmdb_id <= 0 {
            return Ok(Vec::new());
        }
        let path = format!("/tv/{tmdb_id}/episode_groups");
        let Some(raw) = self
            .get_json_opt::<TmdbEpisodeGroupsResponse>(
                &path,
                &[],
                "TMDB episode groups request failed",
            )
            .await?
        else {
            return Ok(Vec::new());
        };

        Ok(raw
            .results
            .into_iter()
            .map(|g| TmdbEpisodeGroupSummary {
                id: g.id,
                name: g.name,
                description: non_empty_trimmed(g.description),
                group_type: g.group_type,
                group_type_label: episode_group_type_label(g.group_type).to_string(),
                episode_count: g.episode_count,
                group_count: g.group_count,
            })
            .collect())
    }

    /// Fetches a specific TMDB episode group's ordered season buckets and renumbered episodes.
    pub async fn tv_episode_group_details(
        &self,
        group_id: &str,
    ) -> Result<TmdbEpisodeGroupDetails> {
        let trimmed = group_id.trim();
        if trimmed.is_empty()
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!("Invalid episode group ID");
        }
        let path = format!("/tv/episode_group/{trimmed}");
        let params = [("language", self.preferences.language.as_str())];
        let raw: TmdbEpisodeGroupDetailRaw = self
            .get_json(&path, &params, "TMDB episode group detail request failed")
            .await?;

        // Merge community-edited episode groups that reuse the same `bucket.order` so callers
        // never receive duplicate `season_number` entries.
        let mut by_order: std::collections::BTreeMap<i32, (String, Vec<TmdbEpisodeGroupItemRaw>)> =
            std::collections::BTreeMap::new();
        for bucket in raw.groups {
            let season_num = bucket.order.max(0);
            let entry = by_order
                .entry(season_num)
                .or_insert_with(|| (bucket.name.clone(), Vec::new()));
            if entry.0.trim().is_empty() && !bucket.name.trim().is_empty() {
                entry.0 = bucket.name;
            }
            entry.1.extend(bucket.episodes);
        }
        let groups: Vec<TmdbEpisodeGroupSeason> = by_order
            .into_iter()
            .map(|(season_num, (name, mut raw_eps))| {
                raw_eps.sort_by_key(|e| (e.order, e.episode_number));
                let episodes = raw_eps
                    .into_iter()
                    .enumerate()
                    .map(|(idx, e)| TmdbEpisodeSummary {
                        season_number: season_num,
                        episode_number: (idx as i32) + 1,
                        title: non_empty(e.name),
                        overview: non_empty(e.overview),
                        air_date: non_empty(e.air_date),
                        runtime_mins: e.runtime.filter(|&r| r > 0),
                    })
                    .collect();
                TmdbEpisodeGroupSeason {
                    order: season_num,
                    name,
                    episodes,
                }
            })
            .collect();

        Ok(TmdbEpisodeGroupDetails {
            id: raw.id,
            name: raw.name,
            description: non_empty_trimmed(raw.description),
            group_type: raw.group_type,
            group_type_label: episode_group_type_label(raw.group_type).to_string(),
            groups,
        })
    }
}

fn extract_tv_credits(
    created_by: Vec<TmdbTvCreatorRaw>,
    agg: TmdbTvAggregateCreditsRaw,
    fallback: TmdbMovieCreditsRaw,
) -> Vec<TmdbCreditPerson> {
    let mut out = Vec::new();
    let mut seen_cast = std::collections::HashSet::new();
    let mut cast_order = 0i32;

    if !agg.cast.is_empty() {
        let mut cast_raw = agg.cast;
        cast_raw.sort_by_key(|c| c.order.unwrap_or(i32::MAX));
        for c in cast_raw {
            if c.id <= 0 || !seen_cast.insert(c.id) {
                continue;
            }
            let Some(name) = non_empty_trimmed(c.name) else {
                continue;
            };
            let character_name = c
                .roles
                .into_iter()
                .find_map(|r| non_empty_trimmed(r.character));
            out.push(TmdbCreditPerson {
                tmdb_id: c.id,
                name,
                credit_type: "cast".to_string(),
                department: Some("Acting".to_string()),
                job: None,
                character_name,
                profile_url: image_url(TMDB_PROFILE_BASE, c.profile_path),
                billing_order: cast_order,
            });
            cast_order += 1;
            if cast_order as usize >= MAX_STORED_CAST {
                break;
            }
        }
    } else {
        let mut cast_raw = fallback.cast;
        cast_raw.sort_by_key(|c| c.order.unwrap_or(i32::MAX));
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
                department: Some("Acting".to_string()),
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
    }

    let mut crew_acc = Vec::new();
    for creator in created_by {
        push_curated_crew(
            &mut crew_acc,
            creator.id,
            creator.name,
            creator.profile_path,
            "Creator",
        );
    }
    if !agg.crew.is_empty() {
        for c in agg.crew {
            let _ = c.department;
            for j in c.jobs {
                if let Some(job) = j.job.as_deref() {
                    push_curated_crew(
                        &mut crew_acc,
                        c.id,
                        c.name.clone(),
                        c.profile_path.clone(),
                        job,
                    );
                }
            }
        }
    } else {
        for c in fallback.crew {
            if let Some(job) = c.job.as_deref() {
                push_curated_crew(&mut crew_acc, c.id, c.name, c.profile_path, job);
            }
        }
    }
    out.extend(finalize_crew(crew_acc));
    out
}
