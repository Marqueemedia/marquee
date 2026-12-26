//! TheTVDB v4 series search, remote-ID lookup, and incremental update polling.
//!
//! Owns `TvdbClient::search_series`, `find_*_by_remote_id`, and `series_updates`/`episode_updates`.
//! Does *not* own JWT auth/transport (`tvdb::mod`), series details (`tvdb::series`), or episode
//! pagination (`tvdb::episodes`).
//! Invariant: canonicalizes search queries via `metadata::normalize_search_query` for relay cache reuse.

use std::collections::HashSet;

use anyhow::Result;

use super::dto::{
    TvdbRemoteIdSearchResponse, TvdbSearchResponse, TvdbSearchResult, TvdbUpdateRecord,
    TvdbUpdatesResponse, TvdbYearRaw, extract_remote_ids, normalize_tvdb_image_url,
};
use super::series::normalize_tvdb_status;
use super::{MAX_UPDATES_PAGES, TvdbClient};
use crate::metadata::normalize_search_query;

impl TvdbClient {
    /// Searches TVDB v4 for TV series (`GET /search?query=...&type=series[&year=...]`).
    pub async fn search_series(
        &self,
        query_text: &str,
        year: Option<i32>,
    ) -> Result<Vec<TvdbSearchResult>> {
        let clean_query = normalize_search_query(query_text);
        if clean_query.is_empty() {
            return Ok(Vec::new());
        }
        let mut params = vec![
            ("query", clean_query),
            ("type", "series".to_string()),
        ];
        if let Some(y) = year.filter(|&y| (1870..=2100).contains(&y)) {
            params.push(("year", y.to_string()));
        }
        let Some(resp): Option<TvdbSearchResponse> =
            self.authorized_get("/search", &params).await?
        else {
            return Ok(Vec::new());
        };

        let pref_lang = self.preferences.preferred_tvdb_lang();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for item in resp.data {
            if item
                .kind
                .as_deref()
                .map(str::trim)
                .is_some_and(|k| !k.is_empty() && !k.eq_ignore_ascii_case("series"))
            {
                continue;
            }
            let tvdb_id = item
                .tvdb_id
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| item.id.as_ref().and_then(TvdbYearRaw::as_year))
                .or_else(|| {
                    item.object_id
                        .as_deref()
                        .and_then(|oid| oid.strip_prefix("series-").or(Some(oid)))
                        .and_then(|s| s.parse::<i32>().ok())
                        .filter(|&v| v > 0)
                });
            let Some(tvdb_id) = tvdb_id else {
                continue;
            };
            if !seen.insert(tvdb_id) {
                continue;
            }

            let original_name = item
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let translated_name = if self.preferences.prefer_english_titles {
                pref_lang
                    .and_then(|l| item.translations.get(l).and_then(|v| v.as_deref()))
                    .or_else(|| item.translations.get("eng").and_then(|v| v.as_deref()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.name_translated
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                    })
            } else {
                pref_lang
                    .filter(|&l| l != "eng")
                    .and_then(|l| item.translations.get(l).and_then(|v| v.as_deref()))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };
            let name = match translated_name.or_else(|| original_name.clone()) {
                Some(n) => n,
                None => continue,
            };

            let overview = pref_lang
                .and_then(|l| item.overviews.get(l).and_then(|v| v.as_deref()))
                .or_else(|| item.overviews.get("eng").and_then(|v| v.as_deref()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.overview
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                });

            let year = item
                .year
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| {
                    item.first_air_time
                        .as_deref()
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse().ok())
                });

            let (imdb_id, tmdb_id) = extract_remote_ids(&item.remote_ids);
            let poster_url =
                normalize_tvdb_image_url(item.image_url).or_else(|| normalize_tvdb_image_url(item.thumbnail));

            let mut aliases = Vec::new();
            for a in item.aliases.into_iter().flatten() {
                let t = a.trim();
                if !t.is_empty()
                    && !t.eq_ignore_ascii_case(&name)
                    && !aliases.iter().any(|e: &String| e.eq_ignore_ascii_case(t))
                {
                    aliases.push(t.to_string());
                }
            }

            out.push(TvdbSearchResult {
                tvdb_id,
                name,
                original_name,
                year,
                overview,
                poster_url,
                status: normalize_tvdb_status(item.status.as_deref()),
                original_language: item
                    .primary_language
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                imdb_id,
                tmdb_id,
                aliases,
            });
        }
        Ok(out)
    }

    /// Resolves an external remote ID (e.g. IMDb `"tt0903747"` or TMDB TV ID) to all matching
    /// TVDB series candidates (deduplicated by `tvdb_id`).
    ///
    /// Numeric IDs can collide across external providers (TMDB, TVMaze, Zap2it, etc.), so callers
    /// resolving numeric TMDB IDs should iterate candidates and verify `series_extended.tmdb_id`.
    pub async fn find_all_series_by_remote_id(
        &self,
        remote_id: &str,
    ) -> Result<Vec<TvdbSearchResult>> {
        let trimmed = remote_id.trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Ok(Vec::new());
        }
        let path = format!("/search/remoteid/{trimmed}");
        let Some(resp): Option<TvdbRemoteIdSearchResponse> =
            self.authorized_get(&path, &[]).await?
        else {
            return Ok(Vec::new());
        };
        let is_imdb = trimmed.starts_with("tt")
            && trimmed.len() > 2
            && trimmed[2..].bytes().all(|b| b.is_ascii_digit());
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for m in resp.data {
            let Some(s) = m.series else {
                continue;
            };
            if s.id <= 0 || !seen.insert(s.id) {
                continue;
            }
            let name = s.name.unwrap_or_default().trim().to_string();
            let year = s
                .year
                .as_ref()
                .and_then(TvdbYearRaw::as_year)
                .or_else(|| {
                    s.first_aired
                        .as_deref()
                        .and_then(|d| d.get(0..4))
                        .and_then(|y| y.parse().ok())
                });
            out.push(TvdbSearchResult {
                tvdb_id: s.id,
                name: name.clone(),
                original_name: (!name.is_empty()).then_some(name),
                year,
                overview: s.overview.filter(|v| !v.trim().is_empty()),
                poster_url: normalize_tvdb_image_url(s.image),
                status: normalize_tvdb_status(s.status.and_then(|st| st.name).as_deref()),
                original_language: s
                    .original_language
                    .map(|v| v.trim().to_ascii_lowercase())
                    .filter(|v| !v.is_empty()),
                imdb_id: is_imdb.then(|| trimmed.to_string()),
                tmdb_id: None,
                aliases: Vec::new(),
            });
        }
        Ok(out)
    }

    /// Resolves an external remote ID (e.g. IMDb `"tt0903747"`) to the first matching TVDB series.
    pub async fn find_series_by_remote_id(
        &self,
        remote_id: &str,
    ) -> Result<Option<TvdbSearchResult>> {
        Ok(self
            .find_all_series_by_remote_id(remote_id)
            .await?
            .into_iter()
            .next())
    }

    async fn updates_by_type_page(
        &self,
        since_unix: i64,
        entity_type: &str,
        max_pages: usize,
    ) -> Result<super::dto::TvdbUpdatesPage> {
        if since_unix <= 0 {
            return Ok(super::dto::TvdbUpdatesPage::default());
        }
        let capped_pages = max_pages.clamp(1, MAX_UPDATES_PAGES);
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut truncated = false;
        for page in 0..capped_pages {
            let query = [
                ("page", page.to_string()),
                ("since", since_unix.to_string()),
                ("type", entity_type.to_string()),
            ];
            let Some(resp): Option<TvdbUpdatesResponse> =
                self.authorized_get("/updates", &query).await?
            else {
                break;
            };
            if resp.data.is_empty() {
                break;
            }
            let mut added = 0usize;
            for item in resp.data {
                let Some(record_id) = item.record_id.filter(|&id| id > 0) else {
                    continue;
                };
                if !seen.insert(record_id) {
                    continue;
                }
                let method = item
                    .method
                    .map(|m| m.trim().to_ascii_lowercase())
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| match item.method_int {
                        Some(1) => "create".to_string(),
                        Some(3) => "delete".to_string(),
                        _ => "update".to_string(),
                    });
                out.push(TvdbUpdateRecord {
                    entity_type: item
                        .entity_type
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| entity_type.to_string()),
                    record_id,
                    series_id: item.series_id.filter(|&id| id > 0),
                    method,
                    timestamp: item.time_stamp.unwrap_or(since_unix),
                });
                added += 1;
            }
            let has_next = resp
                .links
                .and_then(|l| l.next)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .is_some();
            if added == 0 || !has_next {
                break;
            }
            if page + 1 == capped_pages {
                truncated = true;
            }
        }
        Ok(super::dto::TvdbUpdatesPage {
            records: out,
            truncated,
        })
    }

    /// Fetches incremental TVDB series updates since `since_unix`, including whether `max_pages` truncated results.
    pub async fn series_updates_page(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<super::dto::TvdbUpdatesPage> {
        self.updates_by_type_page(since_unix, "series", max_pages)
            .await
    }

    /// Fetches incremental TVDB episode updates since `since_unix`, including whether `max_pages` truncated results.
    pub async fn episode_updates_page(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<super::dto::TvdbUpdatesPage> {
        self.updates_by_type_page(since_unix, "episodes", max_pages)
            .await
    }

    /// Fetches incremental TVDB series updates since `since_unix` (`GET /updates?page=...&since=...&type=series`).
    pub async fn series_updates(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<Vec<TvdbUpdateRecord>> {
        Ok(self.series_updates_page(since_unix, max_pages).await?.records)
    }

    /// Fetches incremental TVDB episode updates since `since_unix` (`GET /updates?page=...&since=...&type=episodes`),
    /// exposing parent `series_id` when present so episode-only edits boost their parent series.
    pub async fn episode_updates(
        &self,
        since_unix: i64,
        max_pages: usize,
    ) -> Result<Vec<TvdbUpdateRecord>> {
        Ok(self.episode_updates_page(since_unix, max_pages).await?.records)
    }
}
