//! TVMaze REST API client (`api.tvmaze.com`) for show broadcast metadata and episode air timestamps.
//!
//! Owns `TvMazeClient`, `TvMazeShowMeta`, and `TvMazeEpisodeAir` for enriching series network info
//! and precise UTC `airstamp` values. Does *not* own primary TVDB/TMDB catalog metadata
//! (`metadata/{tvdb,tmdb}.rs`) or DB persistence (`marquee-core::catalog`).
//! Invariants: follows `/lookup/shows` redirects manually (max 3 hops) with per-hop SSRF validation and `make_sort_title` match guards.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use url::Url;

use marquee_domain::parser::make_sort_title;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, SMALL_MAX_RESPONSE_BYTES, is_public_origin_url,
    read_limited_json, redact_url_secrets, reject_cloud_metadata_url, same_url_origin,
    validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

pub const DEFAULT_TVMAZE_BASE_URL: &str = "https://api.tvmaze.com";

const TVMAZE_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_REDIRECT_HOPS: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvMazeShowMeta {
    pub tvmaze_id: i64,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TvMazeEpisodeAir {
    pub season: i32,
    pub episode: i32,
    #[serde(default)]
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct TvMazeChannel {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TvMazeShowResponse {
    id: i64,
    #[serde(default)]
    name: Option<String>,
    network: Option<TvMazeChannel>,
    #[serde(rename = "webChannel")]
    web_channel: Option<TvMazeChannel>,
}

#[derive(Debug, Deserialize)]
struct TvMazeEpisodeResponse {
    season: Option<i32>,
    number: Option<i32>,
    airdate: Option<String>,
    airstamp: Option<String>,
    runtime: Option<i32>,
}

/// Hardened TVMaze client with safe SSRF-checked manual redirect following and `make_sort_title` guard.
#[derive(Clone)]
pub struct TvMazeClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
}

impl std::fmt::Debug for TvMazeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TvMazeClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .finish()
    }
}

impl TvMazeClient {
    pub fn new(http: HttpClientFactory, base_url: impl AsRef<str>) -> Result<Self> {
        let clean_base = validate_base_url(base_url.as_ref(), DEFAULT_TVMAZE_BASE_URL)?;

        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: clean_base,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// TVMaze `/lookup/shows` commonly issues HTTP 301 redirects to `/shows/{id}`.
    /// Follow up to `MAX_REDIRECT_HOPS` hops manually using a no-redirect client, validating every hop target.
    async fn get_following_safe_redirects(
        &self,
        initial_url: &str,
        initial_query: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        let mut current_url = Url::parse(initial_url).context("Invalid TVMaze URL")?;
        let mut entered_public = is_public_origin_url(&current_url);
        let mut attach_query = true;

        for hop in 0..=MAX_REDIRECT_HOPS {
            reject_cloud_metadata_url(current_url.as_str())?;
            let client = if entered_public {
                self.http
                    .get_or_build_public_only_no_redirects(false, None)
                    .await?
            } else {
                self.http.get_or_build_no_redirects(false, None).await?
            };
            let url_str = current_url.to_string();
            let send_query = attach_query;
            let res = send_with_resilience(&self.resilience, "tvmaze", || {
                let mut req = client.get(&url_str).timeout(TVMAZE_TIMEOUT);
                if send_query && !initial_query.is_empty() {
                    req = req.query(initial_query);
                }
                req
            })
            .await?;

            if matches!(
                res.status(),
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if hop == MAX_REDIRECT_HOPS {
                    bail!("TVMaze exceeded maximum safe redirect hops ({MAX_REDIRECT_HOPS})");
                }
                let location = res
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .context("TVMaze redirect missing Location header")?;
                let next_url = crate::http::validate_redirect_target(
                    &current_url,
                    location,
                    entered_public,
                )
                .await
                .context("Invalid TVMaze redirect Location URL")?;
                entered_public |= is_public_origin_url(&next_url);
                let is_http_upgrade = current_url.scheme() == "http"
                    && next_url.scheme() == "https"
                    && current_url
                        .host_str()
                        .zip(next_url.host_str())
                        .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                    && (current_url.port_or_known_default() == Some(80)
                        && next_url.port_or_known_default() == Some(443)
                        || current_url.port() == next_url.port());
                if !same_url_origin(current_url.as_str(), next_url.as_str()) && !is_http_upgrade {
                    bail!("Blocked TVMaze redirect crossing origin boundary");
                }
                current_url = next_url;
                attach_query = false;
                continue;
            }

            return Ok(res);
        }

        unreachable!("loop returns or errors before exhausting MAX_REDIRECT_HOPS")
    }

    async fn get_show_optional(
        &self,
        url: &str,
        query: &[(&str, &str)],
        allow_bad_request_fallback: bool,
    ) -> Result<Option<TvMazeShowResponse>> {
        let res = self.get_following_safe_redirects(url, query).await?;
        let status = res.status();
        if status == StatusCode::NOT_FOUND
            || (allow_bad_request_fallback
                && matches!(
                    status,
                    StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
                ))
        {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(crate::resilience::ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TVMaze returned HTTP {status}"),
            )
            .into());
        }
        let parsed: TvMazeShowResponse = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .context("Invalid TVMaze show JSON")?;
        Ok(Some(parsed))
    }

    /// Connectivity test against TVMaze API (`/shows/1`), returning round-trip latency in ms.
    pub async fn test_connection(&self) -> Result<u64> {
        let url = format!("{}/shows/1", self.base_url);
        let started = Instant::now();
        let res = self
            .get_following_safe_redirects(&url, &[])
            .await
            .context("Failed to connect to TVMaze")?;
        if !res.status().is_success() {
            let status = res.status();
            return Err(crate::resilience::ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("TVMaze returned HTTP {status}"),
            )
            .into());
        }
        let _: TvMazeShowResponse = read_limited_json(res, SMALL_MAX_RESPONSE_BYTES)
            .await
            .context("TVMaze /shows/1 returned invalid JSON")?;
        Ok(started.elapsed().as_millis() as u64)
    }

    /// Fetch TVMaze show classification (`broadcast` vs `streaming`) and per-episode exact `airstamp`.
    pub async fn fetch_show_and_episodes(
        &self,
        imdb_id: Option<&str>,
        tvdb_id: Option<i32>,
        title: &str,
    ) -> Result<Option<(TvMazeShowMeta, Vec<TvMazeEpisodeAir>)>> {
        let mut show: Option<TvMazeShowResponse> = None;

        // 1. Lookup by IMDb ID
        if let Some(imdb) = imdb_id.map(str::trim).filter(|s| !s.is_empty()) {
            let url = format!("{}/lookup/shows", self.base_url);
            show = self.get_show_optional(&url, &[("imdb", imdb)], true).await?;
        }

        // 2. Lookup by TVDB ID
        if show.is_none()
            && let Some(tvdb) = tvdb_id
        {
            let url = format!("{}/lookup/shows", self.base_url);
            let tvdb_str = tvdb.to_string();
            show = self
                .get_show_optional(&url, &[("thetvdb", tvdb_str.as_str())], true)
                .await?;
        }

        // 3. Fallback: singlesearch by title (strict word-boundary title similarity guard)
        if show.is_none() && !title.trim().is_empty() {
            let url = format!("{}/singlesearch/shows", self.base_url);
            let q = title.trim();
            if let Some(parsed) = self.get_show_optional(&url, &[("q", q)], false).await? {
                let expected = make_sort_title(q);
                let actual = parsed
                    .name
                    .as_deref()
                    .map(make_sort_title)
                    .unwrap_or_default();
                if titles_match_safely(&expected, &actual) {
                    show = Some(parsed);
                } else {
                    tracing::debug!(
                        expected_title = %q,
                        returned_title = ?parsed.name,
                        "ignoring dissimilar TVMaze singlesearch fallback"
                    );
                }
            }
        }

        let Some(show) = show else {
            return Ok(None);
        };

        let (broadcast_type, network_name) = if let Some(net) = show.network {
            (
                Some("broadcast".to_string()),
                net.name.filter(|s| !s.trim().is_empty()),
            )
        } else if let Some(web) = show.web_channel {
            (
                Some("streaming".to_string()),
                web.name.filter(|s| !s.trim().is_empty()),
            )
        } else {
            (None, None)
        };

        let meta = TvMazeShowMeta {
            tvmaze_id: show.id,
            broadcast_type,
            network_name,
        };

        let ep_url = format!("{}/shows/{}/episodes", self.base_url, show.id);
        let res = self.get_following_safe_redirects(&ep_url, &[]).await?;
        let eps_out = if res.status() == StatusCode::NOT_FOUND {
            Vec::new()
        } else if !res.status().is_success() {
            bail!(
                "TVMaze /shows/{}/episodes returned HTTP {}",
                show.id,
                res.status()
            );
        } else {
            let raw_eps: Vec<TvMazeEpisodeResponse> =
                read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                    .await
                    .context("Invalid TVMaze episodes JSON")?;
            let mut out = Vec::with_capacity(raw_eps.len());
            for ep in raw_eps {
                let (Some(season), Some(episode)) = (ep.season, ep.number) else {
                    continue;
                };
                let air_timestamp = ep
                    .airstamp
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc));
                let air_date = ep
                    .airdate
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| s.len() == 10)
                    .map(str::to_string)
                    .or_else(|| air_timestamp.map(|dt| dt.format("%Y-%m-%d").to_string()));
                out.push(TvMazeEpisodeAir {
                    season,
                    episode,
                    air_date,
                    air_timestamp,
                    runtime_mins: ep.runtime.filter(|&r| r > 0),
                });
            }
            out
        };

        Ok(Some((meta, eps_out)))
    }
}

fn starts_with_word_boundary(haystack: &str, prefix: &str) -> bool {
    let Some(rest) = haystack.strip_prefix(prefix) else {
        return false;
    };
    match rest.chars().next() {
        None => true,
        Some(ch) => ch.is_whitespace() || ch.is_ascii_punctuation(),
    }
}

fn titles_match_safely(expected: &str, actual: &str) -> bool {
    if expected.is_empty() || actual.is_empty() {
        return false;
    }
    if expected == actual {
        return true;
    }
    if expected.len().min(actual.len()) < 4 {
        return false;
    }
    starts_with_word_boundary(actual, expected) || starts_with_word_boundary(expected, actual)
}
