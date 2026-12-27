//! Newznab, Torznab, and Torrent RSS indexer client and 3-stage search orchestrator.
//!
//! Owns `probe_capabilities`, `search_indexer`, `search_indexer_with_caps`, `fetch_rss_feed`,
//! and Stage 1→2→3 search fallback logic. Does *not* own HTTP transport (`client::transport`),
//! query sanitization/ID selection (`client::query`), or `<caps>`/`<rss>` XML parsing (`client::xml`).
//! Invariants: 20-second outer deadlines on probe/search, reserved-param pollution blocking,
//! and Stage 1→2→3 fallbacks for unsupported params (`201`/`202`/`203`) and missing IDs (`200`).

mod query;
mod transport;
mod xml;

use std::time::Duration;

use anyhow::Result;
use tracing::debug;
use url::form_urlencoded;

use marquee_domain::{IndexerProtocol, MediaType};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{IndexerCapabilities, IndexerConfig, IndexerError, RawRelease, SearchQueryParams};

pub use self::query::{
    build_api_url_with_path, normalize_torznab_flag, resolve_search_categories,
    sanitize_indexer_search_query,
};
pub use self::xml::{parse_caps_xml, parse_rss_xml};

use self::query::{
    append_movie_year_if_missing, merge_unique_releases, parse_daily_air_date, select_media_ids,
};
use self::transport::{sanitize_indexer_error_text, send_indexer_get, trim_api_key};

const INDEXER_SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
const INDEXER_PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const INDEXER_DEFAULT_LIMIT: usize = 100;
const LOW_YIELD_SUPPLEMENT_THRESHOLD: usize = 5;

const RESERVED_EXTRA_PARAMS: &[&str] = &[
    "t",
    "apikey",
    "api_key",
    "limit",
    "offset",
    "maxage",
    "q",
    "imdbid",
    "tmdbid",
    "tvdbid",
    "season",
    "ep",
];

fn map_indexer_err_redacted(err: IndexerError, config: &IndexerConfig) -> anyhow::Error {
    match err {
        IndexerError::ApiError { code, description } => anyhow::Error::new(IndexerError::ApiError {
            code,
            description: sanitize_indexer_error_text(&description, config),
        }),
        IndexerError::Other(e) => {
            anyhow::anyhow!("{}", sanitize_indexer_error_text(&e.to_string(), config))
        }
        other => other.into(),
    }
}

/// Probe Newznab/Torznab `<caps>` or Torrent RSS feed health within a 20-second outer deadline.
pub async fn probe_capabilities(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
) -> Result<IndexerCapabilities> {
    let deadline = tokio::time::timeout(
        INDEXER_PROBE_TIMEOUT,
        probe_capabilities_inner(http, resilience, config),
    );
    match deadline.await {
        Ok(res) => res,
        Err(_) => anyhow::bail!(
            "Indexer '{}' capability probe timed out after {}s",
            config.name,
            INDEXER_PROBE_TIMEOUT.as_secs()
        ),
    }
}

async fn probe_capabilities_inner(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
) -> Result<IndexerCapabilities> {
    let body = match config.protocol {
        IndexerProtocol::TorrentRss => {
            let feed_url = config.base_url.trim();
            send_indexer_get(
                http,
                resilience,
                config,
                feed_url,
                &[],
                Duration::from_secs(12),
            )
            .await
            .map_err(|e| map_indexer_err_redacted(e, config))?
        }
        IndexerProtocol::Newznab | IndexerProtocol::Torznab => {
            let endpoint = build_api_url_with_path(&config.base_url, config.api_path.as_deref());
            let mut query = vec![("t", "caps".to_string())];
            if let Some(key) = trim_api_key(config) {
                query.push(("apikey", key.to_string()));
            }
            send_indexer_get(
                http,
                resilience,
                config,
                &endpoint,
                &query,
                Duration::from_secs(12),
            )
            .await
            .map_err(|e| map_indexer_err_redacted(e, config))?
        }
    };

    if config.protocol == IndexerProtocol::TorrentRss {
        let items = parse_rss_xml(&body, config.protocol)
            .map_err(|e| map_indexer_err_redacted(e, config))?;
        return Ok(IndexerCapabilities {
            server_title: Some(format!("Torrent RSS Feed ({} items)", items.len())),
            supports_search: false,
            supports_movies: false,
            supports_tv: false,
            supports_anime: false,
            categories: Vec::new(),
            search_params: Vec::new(),
            movie_search_params: Vec::new(),
            tv_search_params: Vec::new(),
        });
    }

    parse_caps_xml(&body).map_err(|e| map_indexer_err_redacted(e, config))
}

/// Execute a 3-stage search (ID primary -> title fallback -> generic `t=search` fallback)
/// within a strict 20-second deadline and per-request instance-owned rate limiting.
pub async fn search_indexer(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    query: &SearchQueryParams,
) -> Result<Vec<RawRelease>> {
    search_indexer_with_caps(http, resilience, config, None, query).await
}

/// Execute a 3-stage search guided by optional cached `<caps>` capabilities.
pub async fn search_indexer_with_caps(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    caps: Option<&IndexerCapabilities>,
    query: &SearchQueryParams,
) -> Result<Vec<RawRelease>> {
    if query.limit == Some(0) {
        return Ok(Vec::new());
    }
    let deadline = tokio::time::timeout(
        INDEXER_SEARCH_TIMEOUT,
        search_indexer_inner(http, resilience, config, caps, query),
    );
    match deadline.await {
        Ok(res) => res,
        Err(_) => anyhow::bail!(
            "Indexer '{}' search timed out after {}s",
            config.name,
            INDEXER_SEARCH_TIMEOUT.as_secs()
        ),
    }
}

/// Fetch the latest RSS feed items without query filtering.
pub async fn fetch_rss_feed(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    categories: &[i32],
) -> Result<Vec<RawRelease>> {
    fetch_rss_feed_page(
        http,
        resilience,
        config,
        categories,
        0,
        INDEXER_DEFAULT_LIMIT,
    )
    .await
}

/// Fetch a single page of RSS feed items using `offset` and `limit`.
/// Plain `TorrentRss` feeds do not support pagination and return an empty page for `offset > 0`.
pub async fn fetch_rss_feed_page(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    categories: &[i32],
    offset: usize,
    limit: usize,
) -> Result<Vec<RawRelease>> {
    if config.protocol == IndexerProtocol::TorrentRss && offset > 0 {
        return Ok(Vec::new());
    }
    let q = SearchQueryParams {
        categories: categories.to_vec(),
        limit: Some(limit),
        offset: (offset > 0).then_some(offset),
        ..Default::default()
    };
    search_indexer(http, resilience, config, &q).await
}

async fn search_indexer_inner(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    caps: Option<&IndexerCapabilities>,
    query: &SearchQueryParams,
) -> Result<Vec<RawRelease>> {
    if config.protocol == IndexerProtocol::TorrentRss {
        let feed_url = config.base_url.trim();
        let body = send_indexer_get(
            http,
            resilience,
            config,
            feed_url,
            &[],
            Duration::from_secs(15),
        )
        .await
        .map_err(|e| map_indexer_err_redacted(e, config))?;
        let mut items = parse_rss_xml(&body, config.protocol)
            .map_err(|e| map_indexer_err_redacted(e, config))?;
        if let Some(q) = query.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if query.raw_query {
                let needle = q.to_ascii_lowercase();
                items.retain(|r| r.title.to_ascii_lowercase().contains(&needle));
            } else {
                let needle = sanitize_indexer_search_query(q).to_ascii_lowercase();
                items.retain(|r| {
                    sanitize_indexer_search_query(&r.title)
                        .to_ascii_lowercase()
                        .contains(&needle)
                });
            }
        }
        if let Some(limit) = query.limit {
            items.truncate(limit);
        }
        return Ok(items);
    }

    let search_type = match query.media_type {
        Some(MediaType::Movie) => "movie",
        Some(MediaType::Series | MediaType::Anime) => "tvsearch",
        None => "search",
    };

    let media_ids = select_media_ids(search_type, query, caps);
    let has_media_id = !media_ids.is_empty();

    let trimmed_title = query
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let daily_parts = parse_daily_air_date(query.air_date.as_deref());
    let has_tv_scope = query.season.is_some_and(|s| s >= 0)
        || daily_parts.is_some()
        || query.absolute_episode.is_some_and(|a| a > 0);

    let skip_typed_movie = search_type == "movie"
        && trimmed_title.is_some()
        && caps.is_some_and(|c| !c.supports_movies && c.supports_search);
    let skip_typed_tv = search_type == "tvsearch"
        && trimmed_title.is_some()
        && caps.is_some_and(|c| !c.supports_tv && c.supports_search);

    let mut movie_needs_generic_fallback = skip_typed_movie;
    let mut tv_needs_generic_fallback = skip_typed_tv;

    // Stage 1: Primary search — try ordered supported media IDs before falling back to text.
    let mut items = if skip_typed_movie || skip_typed_tv {
        Vec::new()
    } else if has_media_id {
        let mut found = Vec::new();
        for (idx, (id_key, id_val)) in media_ids.iter().enumerate() {
            match run_indexer_query(
                http,
                resilience,
                config,
                search_type,
                query,
                false,
                Some((*id_key, id_val.as_str())),
                false,
            )
            .await
            {
                Ok(res) if !res.is_empty() => {
                    found = res;
                    break;
                }
                Ok(_) => {
                    debug!(
                        indexer = %config.name,
                        id_param = *id_key,
                        "Indexer returned 0 hits for structured media ID; trying next ID or fallback"
                    );
                }
                Err(err)
                    if (trimmed_title.is_some() || idx + 1 < media_ids.len())
                        && (err.is_fallback_unsupported_param()
                            || (trimmed_title.is_some()
                                && matches!(err, IndexerError::ApiError { code: 200, .. }))) =>
                {
                    if search_type == "tvsearch" && err.is_fallback_unsupported_param() {
                        tv_needs_generic_fallback = true;
                    }
                    debug!(
                        indexer = %config.name,
                        id_param = *id_key,
                        error = %err,
                        "Indexer rejected structured ID parameter; continuing"
                    );
                }
                Err(err) => return Err(map_indexer_err_redacted(err, config)),
            }
        }
        found
    } else {
        let mut stage1_q = query.clone();
        if search_type == "movie"
            && !query.raw_query
            && let Some(title) = trimmed_title
        {
            stage1_q.query = Some(append_movie_year_if_missing(title, query.year));
        }
        match run_indexer_query(
            http,
            resilience,
            config,
            search_type,
            &stage1_q,
            true,
            None,
            false,
        )
        .await
        {
            Ok(res) => res,
            Err(err)
                if (search_type == "movie" || search_type == "tvsearch")
                    && trimmed_title.is_some()
                    && err.is_fallback_unsupported_param() =>
            {
                if search_type == "movie" {
                    movie_needs_generic_fallback = true;
                } else {
                    tv_needs_generic_fallback = true;
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Indexer rejected typed search parameter; falling back"
                );
                Vec::new()
            }
            Err(err) => return Err(map_indexer_err_redacted(err, config)),
        }
    };

    // Stage 2: Title fallback when structured ID query yielded 0 results, OR low yield on interactive search.
    let should_run_stage2 = !skip_typed_movie
        && !skip_typed_tv
        && has_media_id
        && trimmed_title.is_some()
        && (items.is_empty()
            || (query.supplement_low_yield && items.len() < LOW_YIELD_SUPPLEMENT_THRESHOLD));
    if should_run_stage2 {
        let mut fallback_q = query.clone();
        if search_type == "movie"
            && !query.raw_query
            && let Some(title) = trimmed_title
        {
            fallback_q.query = Some(append_movie_year_if_missing(title, query.year));
        }
        match run_indexer_query(
            http,
            resilience,
            config,
            search_type,
            &fallback_q,
            true,
            None,
            false,
        )
        .await
        {
            Ok(res) => {
                if items.is_empty() {
                    items = res;
                } else {
                    merge_unique_releases(&mut items, res);
                }
            }
            Err(err)
                if (search_type == "tvsearch" || search_type == "movie")
                    && err.is_fallback_unsupported_param() =>
            {
                if search_type == "movie" {
                    movie_needs_generic_fallback = true;
                } else {
                    tv_needs_generic_fallback = true;
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Indexer rejected typed title fallback; continuing to generic search"
                );
            }
            Err(err) => {
                if items.is_empty() {
                    return Err(map_indexer_err_redacted(err, config));
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Low-yield Stage 2 title supplement failed; returning Stage 1 ID hits"
                );
            }
        }
    }

    // Stage 3: Generic `t=search` fallback for TV/Anime (including whole-series) and Movies.
    if items.is_empty()
        && search_type == "tvsearch"
        && let Some(title) = trimmed_title
    {
        if let Some((y, m, d)) = daily_parts {
            let mut text_q = query.clone();
            if text_q.categories.is_empty() {
                text_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            text_q.query = Some(format!("{title} {y} {m} {d}"));
            items = run_indexer_query(
                http,
                resilience,
                config,
                "search",
                &text_q,
                true,
                None,
                true,
            )
            .await
            .map_err(|e| map_indexer_err_redacted(e, config))?;
        } else if let Some(season) = query.season.filter(|&s| s >= 0) {
            let mut text_q = query.clone();
            if text_q.categories.is_empty() {
                text_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            text_q.query = Some(if let Some(ep) = query.episode.filter(|&e| e >= 0) {
                format!("{title} S{:02}E{:02}", season, ep)
            } else {
                format!("{title} S{:02}", season)
            });
            items = run_indexer_query(
                http,
                resilience,
                config,
                "search",
                &text_q,
                true,
                None,
                true,
            )
            .await
            .map_err(|e| map_indexer_err_redacted(e, config))?;
        } else if !has_tv_scope || tv_needs_generic_fallback {
            let mut text_q = query.clone();
            if text_q.categories.is_empty() {
                text_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            text_q.query = Some(title.to_string());
            items = run_indexer_query(
                http,
                resilience,
                config,
                "search",
                &text_q,
                true,
                None,
                true,
            )
            .await
            .map_err(|e| map_indexer_err_redacted(e, config))?;
        }

        if let Some(abs_ep) = query.absolute_episode.filter(|&a| a > 0) {
            let mut abs_q = query.clone();
            if abs_q.categories.is_empty() {
                abs_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            abs_q.query = Some(format!("{title} {abs_ep:02}"));
            match run_indexer_query(
                http,
                resilience,
                config,
                "search",
                &abs_q,
                true,
                None,
                true,
            )
            .await
            {
                Ok(abs_items) => merge_unique_releases(&mut items, abs_items),
                Err(err) if items.is_empty() => {
                    return Err(map_indexer_err_redacted(err, config));
                }
                Err(err) => {
                    tracing::debug!(
                        indexer_id = config.id,
                        error = %map_indexer_err_redacted(err, config),
                        "Stage 3b absolute-episode anime query failed after earlier hits; keeping existing results"
                    );
                }
            }
        }
    } else if items.is_empty()
        && search_type == "movie"
        && let Some(title) = trimmed_title
    {
        let mut text_q = query.clone();
        if text_q.categories.is_empty() {
            text_q.categories = resolve_search_categories(&[], &config.categories, "movie");
        }
        text_q.query = Some(if query.raw_query {
            title.to_string()
        } else {
            append_movie_year_if_missing(title, query.year)
        });
        match run_indexer_query(
            http,
            resilience,
            config,
            "search",
            &text_q,
            true,
            None,
            true,
        )
        .await
        {
            Ok(extra) => items = extra,
            Err(err) if movie_needs_generic_fallback => {
                return Err(map_indexer_err_redacted(err, config));
            }
            Err(err) => {
                tracing::debug!(
                    indexer_id = config.id,
                    error = %map_indexer_err_redacted(err, config),
                    "Movie Stage-3 generic search fallback failed; returning empty list"
                );
            }
        }
    }

    if config.protocol == IndexerProtocol::Newznab
        && !query.interactive
        && let Some(max_days) = config.retention_days.filter(|&d| d > 0)
    {
        let max_hours = f64::from(max_days) * 24.0;
        items.retain(|r| r.age_hours.is_none_or(|h| h <= max_hours));
    }

    if let Some(limit) = query.limit {
        items.truncate(limit);
    }

    Ok(items)
}

#[allow(clippy::too_many_arguments)]
async fn run_indexer_query(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    search_type: &str,
    query: &SearchQueryParams,
    include_text: bool,
    media_id: Option<(&str, &str)>,
    omit_season_ep: bool,
) -> std::result::Result<Vec<RawRelease>, IndexerError> {
    let endpoint = build_api_url_with_path(&config.base_url, config.api_path.as_deref());
    let effective_t = if search_type.trim().is_empty() {
        "search"
    } else {
        search_type
    };
    let mut params: Vec<(&str, String)> = vec![("t", effective_t.to_string())];

    if let Some(key) = trim_api_key(config) {
        params.push(("apikey", key.to_string()));
    }

    if include_text
        && let Some(q) = query.query.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        let effective_q = if query.raw_query {
            q.to_string()
        } else {
            sanitize_indexer_search_query(q)
        };
        params.push(("q", effective_q));
    }

    if let Some((id_key, id_val)) = media_id {
        params.push((id_key, id_val.to_string()));
    }

    if !omit_season_ep {
        if let Some((y, m, d)) = parse_daily_air_date(query.air_date.as_deref()) {
            params.push(("season", y.to_string()));
            params.push(("ep", format!("{m}/{d}")));
        } else {
            if let Some(season) = query.season.filter(|&s| s >= 0) {
                params.push(("season", season.to_string()));
            }
            if let Some(ep) = query.episode.filter(|&e| e >= 0) {
                params.push(("ep", ep.to_string()));
            }
        }
    }

    let cat_search_type = if effective_t == "search" {
        match query.media_type {
            Some(MediaType::Movie) => "movie",
            Some(MediaType::Series | MediaType::Anime) => "tvsearch",
            None => "search",
        }
    } else {
        effective_t
    };
    let cats = resolve_search_categories(&query.categories, &config.categories, cat_search_type);
    if !cats.is_empty() {
        let joined = cats
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        params.push(("cat", joined));
    }

    let limit = query.limit.unwrap_or(INDEXER_DEFAULT_LIMIT).clamp(1, 500);
    params.push(("limit", limit.to_string()));

    if let Some(offset) = query.offset.filter(|&o| o > 0) {
        params.push(("offset", offset.to_string()));
    }

    if config.protocol == IndexerProtocol::Newznab
        && !query.interactive
        && let Some(max_days) = config.retention_days.filter(|&d| d > 0)
    {
        params.push(("maxage", max_days.to_string()));
    }

    let mut owned_extra: Vec<(String, String)> = Vec::new();
    if let Some(extra) = config.additional_params.as_deref() {
        let clean = extra.trim().trim_start_matches(['?', '&']);
        if !clean.is_empty() {
            for (k, v) in form_urlencoded::parse(clean.as_bytes()) {
                let key_trim = k.trim();
                if key_trim.is_empty()
                    || RESERVED_EXTRA_PARAMS
                        .iter()
                        .any(|r| key_trim.eq_ignore_ascii_case(r))
                {
                    continue;
                }
                owned_extra.push((key_trim.to_string(), v.into_owned()));
            }
        }
    }
    for (k, v) in &owned_extra {
        params.push((k.as_str(), v.clone()));
    }

    let xml = send_indexer_get(
        http,
        resilience,
        config,
        &endpoint,
        &params,
        Duration::from_secs(15),
    )
    .await?;
    parse_rss_xml(&xml, config.protocol)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
