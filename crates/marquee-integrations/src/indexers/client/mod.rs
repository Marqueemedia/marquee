//! Newznab, Torznab, and Torrent RSS indexer client and 3-stage search orchestrator.
//!
//! Owns `probe_capabilities`, `search_indexer`, `search_indexer_with_caps`, `fetch_rss_feed`,
//! resilient HTTP GET transport (`send_indexer_get`), and Stage 1→2→3 search fallback logic.
//! Does *not* own query sanitization/ID selection (`client::query`) or `<caps>`/`<rss>` XML
//! parsing (`client::xml`).
//! Invariants: enforces cloud-metadata & proxy SSRF checks, per-indexer `HttpResilience` rate
//! limits + retries, 20-second search deadlines, bounded response sizes, and API key redaction.

mod query;
mod xml;

use std::time::Duration;

use anyhow::Result;
use secrecy::ExposeSecret;
use tracing::debug;
use url::form_urlencoded;

use marquee_domain::{IndexerProtocol, MediaType};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, check_proxy_target_ssrf, is_ssrf_blocked_error,
    read_limited_text, redact_url_secrets, reject_cloud_metadata_url,
};
use crate::resilience::{GatedRetryError, HttpResilience, is_transient_status, parse_retry_after};

use super::{IndexerCapabilities, IndexerConfig, IndexerError, RawRelease, SearchQueryParams};

pub use self::query::{
    build_api_url_with_path, normalize_torznab_flag, resolve_search_categories,
    sanitize_indexer_search_query,
};
pub use self::xml::{parse_caps_xml, parse_rss_xml};

use self::query::{
    append_movie_year_if_missing, merge_unique_releases, parse_daily_air_date, select_media_ids,
};

const INDEXER_SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
const INDEXER_DEFAULT_LIMIT: usize = 100;
const LOW_YIELD_SUPPLEMENT_THRESHOLD: usize = 5;

fn trim_api_key(config: &IndexerConfig) -> Option<&str> {
    config
        .api_key
        .as_ref()
        .map(|s| s.expose_secret().trim())
        .filter(|s| !s.is_empty())
}

fn sanitize_url_for_error(url: &str, config: &IndexerConfig) -> String {
    let mut redacted = redact_url_secrets(url);
    if let Some(key) = trim_api_key(config) {
        redacted = redacted.replace(key, "[REDACTED]");
    }
    redacted
}

async fn send_indexer_get(
    http: &HttpClientFactory,
    resilience: &HttpResilience,
    config: &IndexerConfig,
    url: &str,
    query: &[(&str, String)],
    timeout: Duration,
) -> std::result::Result<String, IndexerError> {
    reject_cloud_metadata_url(url).map_err(|e| IndexerError::SsrfBlocked(e.to_string()))?;

    let proxy_url = config
        .proxy_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if proxy_url.is_some() {
        check_proxy_target_ssrf(url)
            .await
            .map_err(|e| IndexerError::SsrfBlocked(e.to_string()))?;
    }

    let client = http
        .get_or_build_no_redirects(config.allow_insecure_tls, proxy_url)
        .await
        .map_err(IndexerError::Other)?;

    let res = resilience
        .send_with_retry_gated(
            "indexer",
            || async {
                if let Some(rpm) = config.rate_limit_per_min
                    && rpm > 0
                {
                    resilience
                        .check_rate_limit(&config.id, rpm)
                        .await
                        .map_err(|e| IndexerError::LocalRateLimited(e.to_string()))?;
                }
                Ok::<(), IndexerError>(())
            },
            || {
                let mut req = client.get(url).timeout(timeout);
                if !query.is_empty() {
                    req = req.query(query);
                }
                req
            },
        )
        .await
        .map_err(|gated| match gated {
            GatedRetryError::Gate(e) => e,
            GatedRetryError::Http(err) => {
                if err.chain().any(is_ssrf_blocked_error) {
                    return IndexerError::SsrfBlocked(
                        "Blocked indexer URL targeting restricted metadata/link-local address"
                            .to_string(),
                    );
                }
                IndexerError::Other(anyhow::anyhow!(
                    "Indexer request failed ({}): {err}",
                    sanitize_url_for_error(url, config)
                ))
            }
        })?;

    let status = res.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let retry_after = parse_retry_after(res.headers()).map(|d| d.as_secs());
        return Err(IndexerError::RateLimited {
            retry_after_secs: retry_after,
        });
    }
    if is_transient_status(status) {
        return Err(IndexerError::TransientHttp(status.as_u16()));
    }
    if !status.is_success() {
        return Err(IndexerError::HttpStatus(status.as_u16()));
    }

    read_limited_text(res, DEFAULT_MAX_RESPONSE_BYTES)
        .await
        .map_err(IndexerError::Other)
}

/// Probe Newznab/Torznab `<caps>` or Torrent RSS feed health.
pub async fn probe_capabilities(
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
            .map_err(anyhow::Error::from)?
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
            .map_err(anyhow::Error::from)?
        }
    };

    if config.protocol == IndexerProtocol::TorrentRss {
        let items = parse_rss_xml(&body, config.protocol).map_err(anyhow::Error::from)?;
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

    parse_caps_xml(&body).map_err(anyhow::Error::from)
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
    let q = SearchQueryParams {
        categories: categories.to_vec(),
        limit: Some(INDEXER_DEFAULT_LIMIT),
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
        .map_err(anyhow::Error::from)?;
        let mut items = parse_rss_xml(&body, config.protocol).map_err(anyhow::Error::from)?;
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
    let has_tv_scope = query.season.is_some()
        || daily_parts.is_some()
        || query.absolute_episode.is_some_and(|a| a > 0);

    // If cached `<caps>` explicitly advertises that `movie-search` or `tv-search` is unavailable
    // while generic `search` IS available, skip directly to Stage 3 `t=search` to save round-trips.
    let skip_typed_movie = search_type == "movie"
        && trimmed_title.is_some()
        && caps.is_some_and(|c| !c.supports_movies && c.supports_search);
    let skip_typed_tv = search_type == "tvsearch"
        && trimmed_title.is_some()
        && has_tv_scope
        && caps.is_some_and(|c| !c.supports_tv && c.supports_search);

    let mut movie_needs_generic_fallback = skip_typed_movie;

    // Stage 1: Primary search — try ordered supported media IDs before falling back to text.
    // On Stage 1 movie text queries (no media ID, non-raw), append release year to avoid wrong-year floods.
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
                        && err.is_fallback_unsupported_param() =>
                {
                    debug!(
                        indexer = %config.name,
                        id_param = *id_key,
                        error = %err,
                        "Indexer rejected structured ID parameter; continuing"
                    );
                }
                Err(err) => return Err(err.into()),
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
                if (search_type == "movie" || (search_type == "tvsearch" && has_tv_scope))
                    && trimmed_title.is_some()
                    && err.is_fallback_unsupported_param() =>
            {
                if search_type == "movie" {
                    movie_needs_generic_fallback = true;
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Indexer rejected typed search parameter; falling back"
                );
                Vec::new()
            }
            Err(err) => return Err(err.into()),
        }
    };

    // Stage 2: Title fallback when structured ID query yielded 0 results, OR yielded fewer than
    // `LOW_YIELD_SUPPLEMENT_THRESHOLD` results on an interactive search (`supplement_low_yield`).
    let should_run_stage2 = !skip_typed_movie
        && !skip_typed_tv
        && has_media_id
        && trimmed_title.is_some()
        && (items.is_empty()
            || (query.supplement_low_yield && items.len() < LOW_YIELD_SUPPLEMENT_THRESHOLD));
    if should_run_stage2 {
        let mut fallback_q = query.clone();
        if search_type == "movie"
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
                if ((search_type == "tvsearch" && has_tv_scope) || search_type == "movie")
                    && err.is_fallback_unsupported_param() =>
            {
                if search_type == "movie" {
                    movie_needs_generic_fallback = true;
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Indexer rejected typed title fallback; continuing to generic search"
                );
            }
            Err(err) => {
                if items.is_empty() {
                    return Err(err.into());
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Low-yield Stage 2 title supplement failed; returning Stage 1 ID hits"
                );
            }
        }
    }

    // Stage 3: Generic `t=search` fallback for TV/Anime (daily air-date, `SxxExx`/`Sxx`, and
    // absolute anime episode fallback) and for movies when `t=movie` is unsupported.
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
            .map_err(anyhow::Error::from)?;
        } else if let Some(season) = query.season {
            let mut text_q = query.clone();
            if text_q.categories.is_empty() {
                text_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            text_q.query = Some(if let Some(ep) = query.episode {
                format!("{title} S{:02}E{:02}", season.max(0), ep.max(0))
            } else {
                format!("{title} S{:02}", season.max(0))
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
            .map_err(anyhow::Error::from)?;
        }

        // Anime absolute-episode fallback (`"{title} 05"` / `"{title} 1080"`) when SxE/typed
        // queries returned 0 results.
        if items.is_empty()
            && let Some(abs_ep) = query.absolute_episode.filter(|&a| a > 0)
        {
            let mut abs_q = query.clone();
            if abs_q.categories.is_empty() {
                abs_q.categories = resolve_search_categories(&[], &config.categories, "tvsearch");
            }
            abs_q.query = Some(format!("{title} {abs_ep:02}"));
            items = run_indexer_query(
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
            .map_err(anyhow::Error::from)?;
        }
    } else if items.is_empty()
        && search_type == "movie"
        && movie_needs_generic_fallback
        && let Some(title) = trimmed_title
    {
        let mut text_q = query.clone();
        if text_q.categories.is_empty() {
            text_q.categories = resolve_search_categories(&[], &config.categories, "movie");
        }
        text_q.query = Some(append_movie_year_if_missing(title, query.year));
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
        .map_err(anyhow::Error::from)?;
    }

    // Apply Usenet retention filter if configured on Newznab indexers.
    if config.protocol == IndexerProtocol::Newznab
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
            // Newznab/Torznab daily-show convention (same as Sonarr): `season=YYYY&ep=MM/DD`.
            params.push(("season", y.to_string()));
            params.push(("ep", format!("{m}/{d}")));
        } else {
            if let Some(season) = query.season {
                params.push(("season", season.to_string()));
            }
            if let Some(ep) = query.episode {
                params.push(("ep", ep.to_string()));
            }
        }
    }

    let cats = resolve_search_categories(&query.categories, &config.categories, effective_t);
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

    let mut owned_extra: Vec<(String, String)> = Vec::new();
    if let Some(extra) = config.additional_params.as_deref() {
        let clean = extra.trim().trim_start_matches(['?', '&']);
        if !clean.is_empty() {
            for (k, v) in form_urlencoded::parse(clean.as_bytes()) {
                let key_trim = k.trim();
                if key_trim.is_empty()
                    || key_trim.eq_ignore_ascii_case("t")
                    || key_trim.eq_ignore_ascii_case("apikey")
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
mod tests {
    use super::query::normalize_imdb_digits;
    use super::*;

    #[test]
    fn normalize_imdb_digits_rejects_non_numeric_and_zero_values() {
        assert_eq!(normalize_imdb_digits("tt0133093"), Some("0133093"));
        assert_eq!(normalize_imdb_digits("0133093"), Some("0133093"));
        assert_eq!(normalize_imdb_digits("TT1234567"), Some("1234567"));
        assert_eq!(normalize_imdb_digits("N/A"), None);
        assert_eq!(normalize_imdb_digits("tt0000000"), None);
        assert_eq!(normalize_imdb_digits("tt12345/evil"), None);
        assert_eq!(normalize_imdb_digits("tt1234567890123"), None);
    }

    #[test]
    fn sanitize_indexer_search_query_normalizes_ampersands_and_punctuation() {
        assert_eq!(
            sanitize_indexer_search_query("Dungeons & Dragons: Honor Among Thieves"),
            "Dungeons and Dragons Honor Among Thieves"
        );
        assert_eq!(
            sanitize_indexer_search_query("Dungeons & Dragons: Honor Among Thieves 2023"),
            "Dungeons and Dragons Honor Among Thieves 2023"
        );
        assert_eq!(
            sanitize_indexer_search_query("Spider-Man: Across the Spider-Verse"),
            "Spider Man Across the Spider Verse"
        );
        assert_eq!(
            sanitize_indexer_search_query("Mission: Impossible - Dead Reckoning"),
            "Mission Impossible Dead Reckoning"
        );
        assert_eq!(
            sanitize_indexer_search_query("Ocean's Eleven"),
            "Oceans Eleven"
        );
        assert_eq!(
            sanitize_indexer_search_query("3:10 to Yuma"),
            "3 10 to Yuma"
        );
        assert_eq!(
            sanitize_indexer_search_query("Evangelion: 2.0 You Can (Not) Advance"),
            "Evangelion 2.0 You Can Not Advance"
        );
        assert_eq!(sanitize_indexer_search_query("Mr. Robot"), "Mr Robot");
        assert_eq!(
            sanitize_indexer_search_query("(500) Days of Summer"),
            "500 Days of Summer"
        );
        assert_eq!(
            sanitize_indexer_search_query("Who Framed Roger Rabbit?"),
            "Who Framed Roger Rabbit"
        );
        assert_eq!(sanitize_indexer_search_query("Face/Off"), "Face Off");
        assert_eq!(sanitize_indexer_search_query("WALL·E"), "WALL E");
        assert_eq!(
            sanitize_indexer_search_query("Pokémon: Detective Pikachu"),
            "Pokemon Detective Pikachu"
        );
        assert_eq!(sanitize_indexer_search_query("Amélie"), "Amelie");
        assert_eq!(sanitize_indexer_search_query("Ame\u{0301}lie"), "Amelie");
        assert_eq!(
            sanitize_indexer_search_query("Léon: The Professional"),
            "Leon The Professional"
        );
        assert_eq!(
            sanitize_indexer_search_query("Les Misérables"),
            "Les Miserables"
        );
        assert_eq!(
            sanitize_indexer_search_query("Æon Flux & Straße"),
            "Aeon Flux and Strasse"
        );
        assert_eq!(
            sanitize_indexer_search_query("進撃の巨人：Final"),
            "進撃の巨人 Final"
        );
        assert_eq!(sanitize_indexer_search_query("!!!"), "!!!");
        assert_eq!(sanitize_indexer_search_query("   "), "");
    }

    #[test]
    fn parse_rss_xml_ignores_malformed_imdb_attr() {
        let xml = r#"<rss><channel><item>
            <title>Test.2024.1080p</title>
            <enclosure url="https://idx.example/dl/1" length="1000" />
            <torznab:attr name="imdbid" value="N/A" />
        </item></channel></rss>"#;
        let items = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].imdb_id, None);
    }

    #[test]
    fn parse_caps_requires_caps_root_and_rss_accepts_short_tmdb_tvdb_attrs() {
        assert!(matches!(
            parse_caps_xml("<rss><channel></channel></rss>"),
            Err(IndexerError::InvalidXml(_))
        ));

        let xml = r#"<rss><channel><item>
            <title>Test.2024.1080p</title>
            <enclosure url="https://idx.example/dl/1" length="1000" />
            <torznab:attr name="tmdb" value="42" />
            <torznab:attr name="tvdb" value="99" />
        </item></channel></rss>"#;
        let items = parse_rss_xml(xml, IndexerProtocol::Torznab).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].tmdb_id, Some(42));
        assert_eq!(items[0].tvdb_id, Some(99));
    }
}
