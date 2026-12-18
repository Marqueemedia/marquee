use std::collections::HashSet;
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use secrecy::ExposeSecret;
use tracing::{debug, warn};
use url::{Url, form_urlencoded};

use marquee_domain::{DownloadProtocol, IndexerProtocol, MediaType};

use crate::downloads::{extract_magnet_infohash, normalize_infohash};
use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, check_proxy_target_ssrf, is_ssrf_blocked_error,
    read_limited_text, redact_url_secrets, reject_cloud_metadata_url,
};
use crate::resilience::{GatedRetryError, HttpResilience, is_transient_status, parse_retry_after};

use super::{
    IndexerCapabilities, IndexerCategory, IndexerConfig, IndexerError, RawRelease, SearchQueryParams,
};

const INDEXER_SEARCH_TIMEOUT: Duration = Duration::from_secs(20);
const INDEXER_DEFAULT_LIMIT: usize = 100;
const MAX_CAPS_CATEGORIES: usize = 5_000;
const MAX_RSS_ITEMS: usize = 10_000;

/// Construct a full Newznab/Torznab endpoint URL given `base_url` and an optional custom `api_path`.
/// Preserves existing query/fragment components on `base_url` and avoids double-appending `api_path`.
pub fn build_api_url_with_path(base_url: &str, api_path: Option<&str>) -> String {
    let raw_base = base_url.trim();
    let raw_path = api_path.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("/api");
    let clean_path = if raw_path.starts_with('/') {
        raw_path.trim_end_matches('/').to_string()
    } else {
        format!("/{}", raw_path.trim_end_matches('/'))
    };

    if let Ok(mut parsed) = Url::parse(raw_base) {
        let cur_path = parsed.path().trim_end_matches('/');
        if !clean_path.is_empty() && !cur_path.ends_with(&clean_path) {
            let next_path = if cur_path.is_empty() {
                clean_path
            } else {
                format!("{cur_path}{clean_path}")
            };
            parsed.set_path(&next_path);
        }
        let mut s = parsed.to_string();
        if parsed.query().is_none() && parsed.fragment().is_none() {
            s = s.trim_end_matches('/').to_string();
        }
        return s;
    }

    let base = raw_base.trim_end_matches('/');
    if clean_path.is_empty() || base.ends_with(&clean_path) {
        base.to_string()
    } else {
        format!("{base}{clean_path}")
    }
}

/// Filter configured indexer categories to those appropriate for the requested search type,
/// preferring explicit query categories if provided.
pub fn resolve_search_categories(
    explicit: &[i32],
    configured: &[i32],
    search_type: &str,
) -> Vec<i32> {
    if !explicit.is_empty() {
        return explicit.to_vec();
    }
    let filtered: Vec<i32> = configured
        .iter()
        .copied()
        .filter(|&cat| match search_type {
            "movie" => (2000..3000).contains(&cat),
            "tvsearch" => (5000..6000).contains(&cat),
            _ => (2000..3000).contains(&cat) || (5000..6000).contains(&cat),
        })
        .collect();
    if filtered.is_empty() {
        configured.to_vec()
    } else {
        filtered
    }
}

fn fold_latin_diacritic(ch: char) -> Option<&'static str> {
    match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => Some("A"),
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => Some("a"),
        'Æ' => Some("Ae"),
        'æ' => Some("ae"),
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => Some("C"),
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => Some("c"),
        'Ð' | 'Ď' | 'Đ' => Some("D"),
        'ð' | 'ď' | 'đ' => Some("d"),
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => Some("E"),
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => Some("e"),
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => Some("G"),
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => Some("g"),
        'Ĥ' | 'Ħ' => Some("H"),
        'ĥ' | 'ħ' => Some("h"),
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => Some("I"),
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => Some("i"),
        'Ĵ' => Some("J"),
        'ĵ' => Some("j"),
        'Ķ' => Some("K"),
        'ķ' => Some("k"),
        'Ĺ' | 'Ļ' | 'Ľ' | 'Ŀ' | 'Ł' => Some("L"),
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => Some("l"),
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => Some("N"),
        'ñ' | 'ń' | 'ņ' | 'ň' => Some("n"),
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => Some("O"),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => Some("o"),
        'Œ' => Some("Oe"),
        'œ' => Some("oe"),
        'Ŕ' | 'Ŗ' | 'Ř' => Some("R"),
        'ŕ' | 'ŗ' | 'ř' => Some("r"),
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => Some("S"),
        'ś' | 'ŝ' | 'ş' | 'š' => Some("s"),
        'ß' | 'ẞ' => Some("ss"),
        'Ţ' | 'Ť' | 'Ŧ' => Some("T"),
        'ţ' | 'ť' | 'ŧ' => Some("t"),
        'Þ' => Some("Th"),
        'þ' => Some("th"),
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => Some("U"),
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => Some("u"),
        'Ŵ' => Some("W"),
        'ŵ' => Some("w"),
        'Ý' | 'Ŷ' | 'Ÿ' => Some("Y"),
        'ý' | 'ÿ' | 'ŷ' => Some("y"),
        'Ź' | 'Ż' | 'Ž' => Some("Z"),
        'ź' | 'ż' | 'ž' => Some("z"),
        _ => None,
    }
}

/// Sanitize a media title into an indexer-friendly Newznab/Torznab text query (`q=`).
///
/// Scene and P2P release names omit colons, apostrophes, and most punctuation, fold Latin
/// diacritics to ASCII, and normalize `&` to `and` (e.g. `Dungeons & Dragons: Honor Among Thieves`
/// -> `Dungeons and Dragons Honor Among Thieves`, `Pokémon` -> `Pokemon`). Sending raw `:`, `&`,
/// `'`, diacritics, or query-syntax operators (`-`, `(`, `)`, `*`, `"`) directly in `q=` breaks
/// full-text matching on many Newznab/Torznab backends and dramatically reduces hit counts.
///
/// Preserves non-Latin Unicode scripts (CJK, Cyrillic, Greek, etc.) and decimal dots between
/// ASCII digits (e.g. `2.0`). If sanitization would empty a non-empty string (e.g.
/// punctuation-only titles), falls back to the trimmed original input.
pub fn sanitize_indexer_search_query(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 8);
    for (idx, &ch) in chars.iter().enumerate() {
        match ch {
            // Strip apostrophes/single quotes and Unicode combining diacritical marks (NFD)
            // without inserting spaces (`Ocean's` -> `Oceans`, `e\u{0301}` -> `e`).
            '\'' | '’' | '‘' | '`' | 'ʼ' | '\u{0300}'..='\u{036F}' => {}
            // Expand ampersands to `and` (`Dungeons & Dragons` -> `Dungeons and Dragons`).
            '&' | '＆' => out.push_str(" and "),
            // Keep decimal dots strictly between ASCII digits (`2.0`, `3.33`); split `Mr. Robot`.
            '.' => {
                let prev_digit = idx > 0 && chars[idx - 1].is_ascii_digit();
                let next_digit = idx + 1 < chars.len() && chars[idx + 1].is_ascii_digit();
                if prev_digit && next_digit {
                    out.push('.');
                } else {
                    out.push(' ');
                }
            }
            // Replace search-breaking punctuation, dashes, brackets, and query operators with space.
            ':' | '：' | '-' | '–' | '—' | '−' | '/' | '\\' | '(' | ')' | '[' | ']' | '{' | '}'
            | '<' | '>' | ',' | ';' | '!' | '?' | '"' | '“' | '”' | '*' | '+' | '=' | '~' | '^'
            | '|' | '@' | '#' | '$' | '%' | '_' | '·' | '•' | '…' | '¡' | '¿' | '！' | '？'
            | '，' | '；' | '（' | '）' | '【' | '】' | '「' | '」' | '『' | '』' => {
                out.push(' ');
            }
            _ => {
                if let Some(folded) = fold_latin_diacritic(ch) {
                    out.push_str(folded);
                } else {
                    out.push(ch);
                }
            }
        }
    }

    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        trimmed.to_string()
    } else {
        collapsed
    }
}

/// Normalize Torznab/Newznab freeleech & indexer flags to canonical TRaSH / Marquee tokens.
pub fn normalize_torznab_flag(raw: &str) -> String {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "freeleech" | "g_freeleech" | "fl" => "G_Freeleech".to_string(),
        "halfleech" | "g_halfleech" | "freeleech50" => "G_Halfleech".to_string(),
        "freeleech75" | "g_freeleech75" => "G_Freeleech75".to_string(),
        "freeleech25" | "g_freeleech25" => "G_Freeleech25".to_string(),
        "doubleupload" | "double_upload" | "g_doubleupload" | "2x" => "G_DoubleUpload".to_string(),
        "internal" | "g_internal" | "hdb_internal" | "ahd_internal" => "G_Internal".to_string(),
        "scene" | "g_scene" => "G_Scene".to_string(),
        "nuked" | "g_nuked" => "G_Nuked".to_string(),
        "ptp_golden" | "golden" | "golden_popcorn" => "PTP_Golden".to_string(),
        "ptp_approved" | "approved" => "PTP_Approved".to_string(),
        _ => trimmed.to_string(),
    }
}

fn push_unique_flag(flags: &mut Vec<String>, raw: &str) {
    let norm = normalize_torznab_flag(raw);
    if !norm.is_empty() && !flags.iter().any(|f| f.eq_ignore_ascii_case(&norm)) {
        flags.push(norm);
    }
}

fn download_protocol_for(protocol: IndexerProtocol) -> DownloadProtocol {
    match protocol {
        IndexerProtocol::Newznab => DownloadProtocol::Usenet,
        IndexerProtocol::Torznab | IndexerProtocol::TorrentRss => DownloadProtocol::Torrent,
    }
}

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

const LOW_YIELD_SUPPLEMENT_THRESHOLD: usize = 5;

fn parse_daily_air_date(raw: Option<&str>) -> Option<(&str, &str, &str)> {
    let trimmed = raw?.trim();
    let mut parts = trimmed.split('-');
    let y = parts.next()?;
    let m = parts.next()?;
    let d = parts.next()?;
    if parts.next().is_some()
        || y.len() != 4
        || m.len() != 2
        || d.len() != 2
        || !y.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
        || !d.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((y, m, d))
}

fn select_primary_media_id(
    search_type: &str,
    query: &SearchQueryParams,
    caps: Option<&IndexerCapabilities>,
) -> Option<(&'static str, String)> {
    match search_type {
        "movie" => {
            let params = caps.map(|c| c.movie_search_params.as_slice()).unwrap_or(&[]);
            let allow_imdb = params.is_empty() || params.iter().any(|p| p == "imdbid");
            let allow_tmdb = params.is_empty() || params.iter().any(|p| p == "tmdbid");
            if allow_imdb
                && let Some(imdb) = query.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && let Some(digits) = normalize_imdb_digits(imdb)
            {
                return Some(("imdbid", digits.to_string()));
            }
            if allow_tmdb && let Some(tmdb) = query.tmdb_id {
                return Some(("tmdbid", tmdb.to_string()));
            }
            None
        }
        "tvsearch" => {
            let params = caps.map(|c| c.tv_search_params.as_slice()).unwrap_or(&[]);
            let allow_tvdb = params.is_empty() || params.iter().any(|p| p == "tvdbid");
            let allow_imdb = params.is_empty() || params.iter().any(|p| p == "imdbid");
            let allow_tmdb = params.is_empty() || params.iter().any(|p| p == "tmdbid");
            if allow_tvdb && let Some(tvdb) = query.tvdb_id {
                return Some(("tvdbid", tvdb.to_string()));
            }
            if allow_imdb
                && let Some(imdb) = query.imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                && let Some(digits) = normalize_imdb_digits(imdb)
            {
                return Some(("imdbid", digits.to_string()));
            }
            if allow_tmdb && let Some(tmdb) = query.tmdb_id {
                return Some(("tmdbid", tmdb.to_string()));
            }
            None
        }
        _ => None,
    }
}

fn merge_unique_releases(base: &mut Vec<RawRelease>, extra: Vec<RawRelease>) {
    let mut seen_guids: HashSet<String> = base
        .iter()
        .map(|r| r.guid.trim().to_ascii_lowercase())
        .collect();
    let mut seen_hashes: HashSet<String> = base
        .iter()
        .filter_map(|r| r.info_hash.as_deref().map(|h| h.trim().to_ascii_lowercase()))
        .collect();
    for rel in extra {
        let g = rel.guid.trim().to_ascii_lowercase();
        let hash_dup = rel
            .info_hash
            .as_deref()
            .is_some_and(|h| seen_hashes.contains(&h.trim().to_ascii_lowercase()));
        if hash_dup || !seen_guids.insert(g) {
            continue;
        }
        if let Some(ref h) = rel.info_hash {
            seen_hashes.insert(h.trim().to_ascii_lowercase());
        }
        base.push(rel);
    }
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

    let primary_id = select_primary_media_id(search_type, query, caps);
    let has_media_id = primary_id.is_some();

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

    // Stage 1: Primary search (omit `q` when a supported structured media ID exists).
    let mut items = if skip_typed_movie || skip_typed_tv {
        Vec::new()
    } else {
        match run_indexer_query(
            http,
            resilience,
            config,
            search_type,
            query,
            !has_media_id,
            primary_id.as_ref().map(|(k, v)| (*k, v.as_str())),
            false,
        )
        .await
        {
            Ok(res) => res,
            Err(err)
                if (has_media_id
                    || search_type == "movie"
                    || (search_type == "tvsearch" && has_tv_scope))
                    && trimmed_title.is_some()
                    && err.is_fallback_unsupported_param() =>
            {
                if search_type == "movie" && !has_media_id {
                    movie_needs_generic_fallback = true;
                }
                debug!(
                    indexer = %config.name,
                    error = %err,
                    "Indexer rejected structured ID/type parameter; falling back"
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
            && let Some(year) = query.year
            && let Some(title) = trimmed_title
        {
            let year_str = year.to_string();
            if !title.contains(&year_str) {
                fallback_q.query = Some(format!("{title} {year_str}"));
            }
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
        if let Some(year) = query.year {
            let year_str = year.to_string();
            if !title.contains(&year_str) {
                text_q.query = Some(format!("{title} {year_str}"));
            }
        }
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

    let all_params: Vec<(&str, String)> = params;
    let xml = send_indexer_get(
        http,
        resilience,
        config,
        &endpoint,
        &all_params,
        Duration::from_secs(15),
    )
    .await?;
    parse_rss_xml(&xml, config.protocol)
}

fn normalize_imdb_digits(raw: &str) -> Option<&str> {
    let digits = raw
        .trim()
        .strip_prefix("tt")
        .or_else(|| raw.trim().strip_prefix("TT"))
        .or_else(|| raw.trim().strip_prefix("Tt"))
        .or_else(|| raw.trim().strip_prefix("tT"))
        .unwrap_or_else(|| raw.trim())
        .trim();
    if !digits.is_empty()
        && digits.len() <= 12
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !digits.bytes().all(|b| b == b'0')
    {
        Some(digits)
    } else {
        None
    }
}

fn local_xml_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn decode_named_xml_entity(name: &str) -> Option<&'static str> {
    match name {
        "lt" => Some("<"),
        "gt" => Some(">"),
        "amp" => Some("&"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" => Some(" "),
        "ndash" | "mdash" => Some("-"),
        _ => None,
    }
}

fn decode_general_ref(e: &quick_xml::events::BytesRef<'_>) -> String {
    match e.resolve_char_ref() {
        Ok(Some(ch)) => ch.to_string(),
        _ => {
            let raw = e.as_ref();
            decode_named_xml_entity(raw)
                .map(str::to_string)
                .unwrap_or_else(|| format!("&{raw};"))
        }
    }
}

fn decode_xml_attr_fallback(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        let semi = after_amp
            .find(';')
            .filter(|&len| len > 0 && len <= 12 && !after_amp[..len].contains('&'));
        if let Some(len) = semi {
            let entity = &after_amp[..len];
            let decoded_char = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = entity.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                None
            };
            if let Some(ch) = decoded_char {
                out.push(ch);
                rest = &after_amp[len + 1..];
                continue;
            } else if let Some(named) = decode_named_xml_entity(entity) {
                out.push_str(named);
                rest = &after_amp[len + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn read_xml_attr(e: &quick_xml::events::BytesStart<'_>, target_name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case(target_name) {
            if let Ok(val) = attr.normalized_value(XmlVersion::Implicit1_0) {
                return Some(val.into_owned());
            }
            return Some(decode_xml_attr_fallback(attr.value.as_ref()));
        }
    }
    None
}

fn check_root_error_element(
    e: &quick_xml::events::BytesStart<'_>,
) -> std::result::Result<(), IndexerError> {
    let code = read_xml_attr(e, "code")
        .and_then(|c| c.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let description = read_xml_attr(e, "description")
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "Unknown indexer error".to_string());
    Err(IndexerError::ApiError { code, description })
}

/// Single-pass parser for Newznab/Torznab `<caps>` XML documents (also rejects root `<error>`).
pub fn parse_caps_xml(xml: &str) -> std::result::Result<IndexerCapabilities, IndexerError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut depth: usize = 0;

    let mut caps = IndexerCapabilities {
        server_title: None,
        supports_search: false,
        supports_movies: false,
        supports_tv: false,
        supports_anime: false,
        categories: Vec::new(),
        search_params: Vec::new(),
        movie_search_params: Vec::new(),
        tv_search_params: Vec::new(),
    };
    let mut seen_cats = HashSet::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                apply_caps_element(local, e, &mut caps, &mut seen_cats);
                depth = depth.saturating_add(1);
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                apply_caps_element(local, e, &mut caps, &mut seen_cats);
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(IndexerError::InvalidXml(err.to_string())),
            _ => {}
        }
    }

    Ok(caps)
}

fn parse_supported_params_attr(e: &quick_xml::events::BytesStart<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(raw) = read_xml_attr(e, "supportedParams") {
        for part in raw.split(',') {
            let norm = part.trim().to_ascii_lowercase();
            if !norm.is_empty() && !out.contains(&norm) {
                out.push(norm);
            }
        }
    }
    out
}

fn apply_caps_element(
    local: &str,
    e: &quick_xml::events::BytesStart<'_>,
    caps: &mut IndexerCapabilities,
    seen_cats: &mut HashSet<i32>,
) {
    if local.eq_ignore_ascii_case("server") {
        if let Some(title) = read_xml_attr(e, "title") {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                caps.server_title = Some(trimmed.to_string());
            }
        }
    } else if local.eq_ignore_ascii_case("search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_search = true;
            caps.search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("movie-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_movies = true;
            caps.movie_search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("tv-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_tv = true;
            caps.tv_search_params = parse_supported_params_attr(e);
        }
    } else if local.eq_ignore_ascii_case("anime-search") {
        if read_xml_attr(e, "available").is_some_and(|v| v.trim().eq_ignore_ascii_case("yes")) {
            caps.supports_anime = true;
        }
    } else if (local.eq_ignore_ascii_case("category") || local.eq_ignore_ascii_case("subcat"))
        && let Some(id) = read_xml_attr(e, "id").and_then(|s| s.trim().parse::<i32>().ok())
    {
        if (5070..=5079).contains(&id) {
            caps.supports_anime = true;
        }
        if seen_cats.len() < MAX_CAPS_CATEGORIES && seen_cats.insert(id) {
            let name = read_xml_attr(e, "name")
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("Category {id}"));
            caps.categories.push(IndexerCategory { id, name });
        }
    }
}

#[derive(Default)]
struct PendingRssItem {
    guid: String,
    title: String,
    link: String,
    enclosure_url: String,
    magnet_attr: String,
    info_url: Option<String>,
    size_bytes: Option<u64>,
    seeders: Option<i32>,
    leechers: Option<i32>,
    peers: Option<i32>,
    grabs: Option<i32>,
    info_hash: Option<String>,
    published_at: Option<DateTime<Utc>>,
    age_hours: Option<f64>,
    categories: Vec<i32>,
    download_volume_factor: Option<f64>,
    upload_volume_factor: Option<f64>,
    flags: Vec<String>,
    language: Option<String>,
    imdb_id: Option<String>,
    tmdb_id: Option<i32>,
    tvdb_id: Option<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemTextTag {
    Title,
    Guid,
    Link,
    Comments,
    Size,
    PubDate,
}

impl ItemTextTag {
    fn from_local(local: &str) -> Option<Self> {
        if local.eq_ignore_ascii_case("title") {
            Some(Self::Title)
        } else if local.eq_ignore_ascii_case("guid") {
            Some(Self::Guid)
        } else if local.eq_ignore_ascii_case("link") {
            Some(Self::Link)
        } else if local.eq_ignore_ascii_case("comments") {
            Some(Self::Comments)
        } else if local.eq_ignore_ascii_case("size") {
            Some(Self::Size)
        } else if local.eq_ignore_ascii_case("pubdate") {
            Some(Self::PubDate)
        } else {
            None
        }
    }
}

/// Single-pass parser for Newznab/Torznab/RSS `<item>` responses (also rejects root `<error>`).
pub fn parse_rss_xml(
    xml: &str,
    protocol: IndexerProtocol,
) -> std::result::Result<Vec<RawRelease>, IndexerError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut depth: usize = 0;

    let dl_protocol = download_protocol_for(protocol);
    let now = Utc::now();
    let mut releases = Vec::new();
    let mut current: Option<PendingRssItem> = None;
    let mut item_depth: Option<usize> = None;
    let mut active_tag: Option<ItemTextTag> = None;
    let mut current_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if local.eq_ignore_ascii_case("item") && current.is_none() {
                    current = Some(PendingRssItem::default());
                    item_depth = Some(depth);
                    active_tag = None;
                    current_text.clear();
                } else if let (Some(item), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    handle_item_element_attrs(local, e, item);
                    let is_unprefixed = !qname.as_ref().contains(':');
                    active_tag = if is_unprefixed {
                        ItemTextTag::from_local(local)
                    } else {
                        None
                    };
                    current_text.clear();
                }
                depth = depth.saturating_add(1);
            }
            Ok(Event::Empty(ref e)) => {
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if depth == 0 && local.eq_ignore_ascii_case("error") {
                    check_root_error_element(e)?;
                }
                if let (Some(item), Some(id_depth)) = (current.as_mut(), item_depth)
                    && depth == id_depth.saturating_add(1)
                {
                    handle_item_element_attrs(local, e, item);
                }
            }
            Ok(Event::Text(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(e.as_ref());
                }
            }
            Ok(Event::CData(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if active_tag.is_some() {
                    current_text.push_str(&decode_general_ref(e));
                }
            }
            Ok(Event::End(ref e)) => {
                depth = depth.saturating_sub(1);
                let qname = e.name();
                let local = local_xml_name(qname.as_ref());
                if item_depth.is_some_and(|id_depth| depth == id_depth)
                    && local.eq_ignore_ascii_case("item")
                {
                    item_depth = None;
                    active_tag = None;
                    current_text.clear();
                    if let Some(item) = current.take()
                        && releases.len() < MAX_RSS_ITEMS
                        && let Some(release) = finalize_rss_item(item, dl_protocol)
                    {
                        releases.push(release);
                    }
                } else if let (Some(item), Some(id_depth), Some(tag)) =
                    (current.as_mut(), item_depth, active_tag)
                    && depth == id_depth.saturating_add(1)
                {
                    let trimmed = current_text.trim();
                    if !trimmed.is_empty() {
                        match tag {
                            ItemTextTag::Title => item.title = trimmed.to_string(),
                            ItemTextTag::Guid => item.guid = trimmed.to_string(),
                            ItemTextTag::Link => item.link = trimmed.to_string(),
                            ItemTextTag::Comments => item.info_url = Some(trimmed.to_string()),
                            ItemTextTag::Size => {
                                if let Ok(sz) = trimmed.parse::<u64>()
                                    && sz > 0
                                    && item.size_bytes.is_none()
                                {
                                    item.size_bytes = Some(sz);
                                }
                            }
                            ItemTextTag::PubDate => {
                                if let Some(dt) = parse_rss_datetime(trimmed) {
                                    item.published_at = Some(dt);
                                    let age = (now - dt).num_seconds() as f64 / 3600.0;
                                    item.age_hours = Some(age.max(0.0));
                                }
                            }
                        }
                    }
                    active_tag = None;
                    current_text.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => {
                warn!(error = %err, "Failed to parse indexer RSS XML response");
                return Err(IndexerError::InvalidXml(err.to_string()));
            }
            _ => {}
        }
    }

    Ok(releases)
}

fn handle_item_element_attrs(
    local: &str,
    e: &quick_xml::events::BytesStart<'_>,
    item: &mut PendingRssItem,
) {
    if local.eq_ignore_ascii_case("enclosure") {
        if let Some(u) = read_xml_attr(e, "url") {
            let trimmed = u.trim();
            if !trimmed.is_empty() {
                item.enclosure_url = trimmed.to_string();
            }
        }
        if item.size_bytes.is_none()
            && let Some(len) = read_xml_attr(e, "length").and_then(|s| s.trim().parse::<u64>().ok())
            && len > 0
        {
            item.size_bytes = Some(len);
        }
    } else if local.eq_ignore_ascii_case("attr")
        && let (Some(name), Some(value)) = (read_xml_attr(e, "name"), read_xml_attr(e, "value"))
    {
        let attr_name = name.trim().to_ascii_lowercase();
        let attr_val = value.trim();
        if attr_val.is_empty() {
            return;
        }
        match attr_name.as_str() {
            "category" => {
                if let Ok(cat) = attr_val.parse::<i32>()
                    && !item.categories.contains(&cat)
                {
                    item.categories.push(cat);
                }
            }
            "size" => {
                if let Ok(sz) = attr_val.parse::<u64>()
                    && sz > 0
                {
                    item.size_bytes = Some(sz);
                }
            }
            "seeders" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.seeders = Some(n);
                }
            }
            "peers" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.peers = Some(n);
                }
            }
            "leechers" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.leechers = Some(n);
                }
            }
            "grabs" => {
                if let Ok(n) = attr_val.parse::<i32>()
                    && n >= 0
                {
                    item.grabs = Some(n);
                }
            }
            "infohash" => {
                if let Some(normalized) = normalize_infohash(attr_val) {
                    item.info_hash = Some(normalized);
                }
            }
            "magneturl" => {
                if item.magnet_attr.is_empty() {
                    item.magnet_attr = attr_val.to_string();
                }
            }
            "downloadvolumefactor" => {
                if let Ok(factor) = attr_val.parse::<f64>()
                    && factor.is_finite()
                {
                    item.download_volume_factor = Some(factor);
                    if factor <= 0.0 {
                        push_unique_flag(&mut item.flags, "G_Freeleech");
                    } else if (factor - 0.25).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Freeleech75");
                    } else if (factor - 0.5).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Halfleech");
                    } else if (factor - 0.75).abs() < 0.01 {
                        push_unique_flag(&mut item.flags, "G_Freeleech25");
                    }
                }
            }
            "uploadvolumefactor" => {
                if let Ok(factor) = attr_val.parse::<f64>()
                    && factor.is_finite()
                {
                    item.upload_volume_factor = Some(factor);
                    if factor >= 2.0 {
                        push_unique_flag(&mut item.flags, "G_DoubleUpload");
                    }
                }
            }
            "tag" | "tags" | "flag" | "flags" | "indexerflag" | "indexerflags" => {
                for part in attr_val.split([',', ';']) {
                    push_unique_flag(&mut item.flags, part);
                }
            }
            "language" => {
                item.language = Some(attr_val.to_string());
            }
            "imdb" | "imdbid" => {
                if let Some(digits) = normalize_imdb_digits(attr_val) {
                    item.imdb_id = Some(format!("tt{digits}"));
                }
            }
            "tmdbid" => {
                if let Ok(id) = attr_val.parse::<i32>()
                    && id > 0
                {
                    item.tmdb_id = Some(id);
                }
            }
            "tvdbid" => {
                if let Ok(id) = attr_val.parse::<i32>()
                    && id > 0
                {
                    item.tvdb_id = Some(id);
                }
            }
            _ => {}
        }
    }
}

fn parse_rss_datetime(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(raw)
        .or_else(|_| DateTime::parse_from_rfc3339(raw))
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn finalize_rss_item(item: PendingRssItem, protocol: DownloadProtocol) -> Option<RawRelease> {
    let title = item.title.trim().to_string();
    let download_url = if !item.enclosure_url.is_empty() {
        item.enclosure_url
    } else if !item.link.is_empty() {
        item.link
    } else {
        item.magnet_attr.clone()
    };
    if title.is_empty() || download_url.trim().is_empty() {
        return None;
    }

    let guid = if item.guid.trim().is_empty() {
        download_url.clone()
    } else {
        item.guid
    };

    let info_hash = item
        .info_hash
        .or_else(|| extract_magnet_infohash(&download_url))
        .or_else(|| {
            (!item.magnet_attr.is_empty())
                .then(|| extract_magnet_infohash(&item.magnet_attr))
                .flatten()
        });

    let is_freeleech = item.download_volume_factor.is_some_and(|v| v <= 0.0)
        || item
            .flags
            .iter()
            .any(|f| f.eq_ignore_ascii_case("G_Freeleech"));

    let leechers = item.leechers.or_else(|| match (item.peers, item.seeders) {
        (Some(p), Some(s)) => Some(p.saturating_sub(s).max(0)),
        (Some(p), None) => Some(p),
        _ => None,
    });
    let peers = item.peers.or_else(|| match (item.seeders, leechers) {
        (Some(s), Some(l)) => Some(s.saturating_add(l)),
        (None, Some(l)) => Some(l),
        _ => None,
    });

    Some(RawRelease {
        guid,
        title,
        download_url,
        info_url: item.info_url,
        protocol,
        size_bytes: item.size_bytes,
        seeders: item.seeders,
        leechers,
        peers,
        grabs: item.grabs,
        info_hash,
        published_at: item.published_at,
        age_hours: item.age_hours,
        categories: item.categories,
        download_volume_factor: item.download_volume_factor,
        is_freeleech,
        flags: item.flags,
        language: item.language,
        imdb_id: item.imdb_id,
        tmdb_id: item.tmdb_id,
        tvdb_id: item.tvdb_id,
    })
}

#[cfg(test)]
mod tests {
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
        assert_eq!(
            sanitize_indexer_search_query("Amélie"),
            "Amelie"
        );
        assert_eq!(
            sanitize_indexer_search_query("Ame\u{0301}lie"),
            "Amelie"
        );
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
}
