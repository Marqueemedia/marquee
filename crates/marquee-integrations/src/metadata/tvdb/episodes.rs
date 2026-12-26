//! TheTVDB v4 paginated episode fetching (`default` / `official` / `absolute` / `dvd`).
//!
//! Owns `TvdbClient::series_episodes*` and conditional (`If-None-Match`) page-0 revalidation.
//! Does *not* own JWT auth/transport (`tvdb::mod`) or extended series metadata (`tvdb::series`).
//! Invariant: caps pagination to prevent runaway loops and normalizes episode ordering keys.

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};

use super::dto::{TvdbEpisode, TvdbEpisodesFetch, TvdbEpisodesResponse, normalize_tvdb_image_url};
use super::{MAX_EPISODE_PAGES, MAX_SERIES_EPISODES, TvdbClient};
use crate::metadata::ConditionalFetch;

impl TvdbClient {

    pub async fn series_episodes(
        &self,
        tvdb_id: i32,
        season_type: &str,
    ) -> Result<Vec<TvdbEpisode>> {
        self.series_episodes_in_language(tvdb_id, season_type, None)
            .await
    }

    async fn fetch_episodes_pages_conditional(
        &self,
        path: &str,
        is_absolute: bool,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<TvdbEpisodesFetch>> {
        let mut episodes = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut single_page_etag: Option<String> = None;
        let mut truncated = false;
        for page in 0..MAX_EPISODE_PAGES {
            let query = [("page", page.to_string())];
            let page_etag = if page == 0 { if_none_match } else { None };
            let Some(fetched): Option<ConditionalFetch<TvdbEpisodesResponse>> =
                self.authorized_get_conditional(path, &query, page_etag).await?
            else {
                break;
            };
            let ConditionalFetch::Modified { value: resp, etag } = fetched else {
                if page == 0 {
                    return Ok(ConditionalFetch::NotModified);
                }
                break;
            };
            let has_next = resp
                .links
                .and_then(|l| l.next)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .is_some();
            if page == 0 && !has_next {
                single_page_etag = etag;
            }
            let raw_eps = resp.data.map(|d| d.episodes).unwrap_or_default();
            if raw_eps.is_empty() {
                break;
            }
            let mut added_this_page = 0usize;
            for ep in raw_eps {
                let (season_number, episode_number) = if is_absolute {
                    let s = ep.season_number.unwrap_or(1);
                    let Some(e) = ep.number.or(ep.absolute_number) else {
                        continue;
                    };
                    (s, e)
                } else {
                    let (Some(s), Some(e)) = (ep.season_number, ep.number) else {
                        continue;
                    };
                    (s, e)
                };
                if season_number < 0 || episode_number < 0 || !seen_ids.insert(ep.id) {
                    continue;
                }
                episodes.push(TvdbEpisode {
                    id: ep.id,
                    season_number,
                    episode_number,
                    absolute_number: ep.absolute_number.filter(|&n| n > 0),
                    title: ep.name.filter(|s| !s.trim().is_empty()),
                    overview: ep.overview.filter(|s| !s.trim().is_empty()),
                    air_date: ep.aired.filter(|s| !s.trim().is_empty()),
                    runtime_mins: ep.runtime.filter(|&r| r > 0),
                    image_url: normalize_tvdb_image_url(ep.image),
                    airs_before_season: ep.airs_before_season.filter(|&n| n >= 0),
                    airs_before_episode: ep.airs_before_episode.filter(|&n| n > 0),
                    airs_after_season: ep.airs_after_season.filter(|&n| n >= 0),
                });
                added_this_page += 1;
                if episodes.len() >= MAX_SERIES_EPISODES {
                    truncated = true;
                    break;
                }
            }
            if episodes.len() >= MAX_SERIES_EPISODES {
                truncated = true;
                break;
            }
            if added_this_page == 0 || !has_next {
                break;
            }
            if page + 1 == MAX_EPISODE_PAGES {
                truncated = true;
            }
        }
        Ok(ConditionalFetch::Modified {
            value: TvdbEpisodesFetch {
                episodes,
                truncated,
            },
            etag: single_page_etag,
        })
    }

    pub async fn series_episodes_in_language(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
    ) -> Result<Vec<TvdbEpisode>> {
        match self
            .series_episodes_in_language_conditional(tvdb_id, season_type, lang, None)
            .await?
        {
            ConditionalFetch::Modified { value, .. } => Ok(value),
            ConditionalFetch::NotModified => {
                bail!("TVDB v4 /series/{tvdb_id}/episodes returned unexpected 304 Not Modified")
            }
        }
    }

    /// Conditionally fetches series episodes with optional page-0 `If-None-Match` (`ETag`)
    /// revalidation, preserving whether pagination caps truncated the series.
    pub async fn series_episodes_in_language_conditional_with_meta(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<TvdbEpisodesFetch>> {
        if tvdb_id <= 0 {
            return Ok(ConditionalFetch::Modified {
                value: TvdbEpisodesFetch::default(),
                etag: None,
            });
        }
        let clean_type = season_type.trim();
        let clean_type = if clean_type.is_empty() {
            "default"
        } else if clean_type
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            clean_type
        } else {
            bail!("Invalid TVDB season_type");
        };
        let is_absolute = clean_type.eq_ignore_ascii_case("absolute");

        let clean_lang = match lang.map(str::trim).filter(|s| !s.is_empty()) {
            Some(l)
                if l.len() <= 16
                    && l.chars()
                        .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '_') =>
            {
                Some(l.to_ascii_lowercase())
            }
            Some(_) => bail!("Invalid TVDB translation language"),
            None => None,
        };

        let fallback_path = format!("/series/{tvdb_id}/episodes/{clean_type}");
        let Some(lang_code) = clean_lang else {
            return self
                .fetch_episodes_pages_conditional(&fallback_path, is_absolute, if_none_match)
                .await;
        };

        let localized_path = format!("{fallback_path}/{lang_code}");
        let localized_fetch = self
            .fetch_episodes_pages_conditional(&localized_path, is_absolute, if_none_match)
            .await?;
        let ConditionalFetch::Modified {
            value: mut fetch_res,
            etag: mut reusable_etag,
        } = localized_fetch
        else {
            return Ok(ConditionalFetch::NotModified);
        };
        if fetch_res.episodes.is_empty() {
            return match self
                .fetch_episodes_pages_conditional(&fallback_path, is_absolute, None)
                .await?
            {
                ConditionalFetch::Modified { value, .. } => Ok(ConditionalFetch::Modified {
                    value,
                    etag: None,
                }),
                ConditionalFetch::NotModified => Ok(ConditionalFetch::Modified {
                    value: TvdbEpisodesFetch::default(),
                    etag: None,
                }),
            };
        }

        // TVDB v4 `/episodes/{season_type}/{lang}` performs strict language lookup without
        // server-side fallback. Only trigger unlocalized backfill when at least one already-aired
        // (or undated) episode lacks a title so future TBA episodes never disable ETag caching.
        let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let needs_backfill = fetch_res.episodes.iter().any(|ep| {
            ep.title.is_none()
                && ep
                    .air_date
                    .as_deref()
                    .is_none_or(|d| d.len() < 10 || &d[..10] <= today.as_str())
        });
        if needs_backfill {
            reusable_etag = None;
            if let Ok(ConditionalFetch::Modified {
                value: native_res, ..
            }) = self
                .fetch_episodes_pages_conditional(&fallback_path, is_absolute, None)
                .await
                && !native_res.episodes.is_empty()
            {
                let native_by_id: HashMap<i64, (Option<String>, Option<String>)> = native_res
                    .episodes
                    .into_iter()
                    .map(|ep| (ep.id, (ep.title, ep.overview)))
                    .collect();
                for ep in &mut fetch_res.episodes {
                    if let Some((native_title, native_overview)) = native_by_id.get(&ep.id) {
                        if ep.title.is_none() {
                            ep.title = native_title.clone();
                        }
                        if ep.overview.is_none() {
                            ep.overview = native_overview.clone();
                        }
                    }
                }
            }
        }
        Ok(ConditionalFetch::Modified {
            value: fetch_res,
            etag: reusable_etag,
        })
    }

    /// Conditionally fetches series episodes with optional page-0 `If-None-Match` (`ETag`)
    /// revalidation. Only returns a reusable `etag` when the episode list fits in a single page
    /// without needing cross-endpoint translation backfill.
    pub async fn series_episodes_in_language_conditional(
        &self,
        tvdb_id: i32,
        season_type: &str,
        lang: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<ConditionalFetch<Vec<TvdbEpisode>>> {
        match self
            .series_episodes_in_language_conditional_with_meta(
                tvdb_id,
                season_type,
                lang,
                if_none_match,
            )
            .await?
        {
            ConditionalFetch::NotModified => Ok(ConditionalFetch::NotModified),
            ConditionalFetch::Modified { value, etag } => Ok(ConditionalFetch::Modified {
                value: value.episodes,
                etag,
            }),
        }
    }

}
