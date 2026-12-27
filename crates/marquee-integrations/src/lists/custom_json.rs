//! Radarr/Sonarr/StevenLu-compatible Custom JSON import list provider adapter.
//!
//! Owns [`CustomJsonImportConfig`] and [`CustomJsonImportListProvider`] implementing
//! [`ImportListProvider`] over user-supplied HTTP(S) JSON feeds (top-level arrays or wrapped
//! `items`/`results`/`movies`/`shows`/`series` envelopes) with flexible ID/field aliases.
//! Does *not* own DB persistence or anti-exfiltration credential checks (`marquee-core::import_lists`).
//! Invariants: per-hop DNS SSRF blocking, 4 MiB body ceiling, custom auth header validation,
//! cross-origin secret stripping on redirects, and full secret redaction on errors.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::HttpClientFactory;
use crate::metadata::TMDB_IMAGE_BASE;
use crate::resilience::HttpResilience;

use super::http_fetch::{
    FeedFetchOptions, IMPORT_LIST_RATE_LIMIT_RPS, MAX_IMPORT_LIST_RESPONSE_BYTES, fetch_feed_bytes,
    sanitize_https_poster_url, validate_custom_auth_header_name, validate_feed_url,
};
use super::rss_parser::parse_leading_imdb_id;
use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

const MAX_SCANNED_JSON_ENTRIES: usize = 5_000;
const MAX_OVERVIEW_CHARS: usize = 1_000;

/// Provider-specific configuration stored in `import_lists.config_json` for Custom JSON feeds.
///
/// The optional secret value for `auth_header_name` is stored encrypted in `import_lists.secret_enc`
/// and never in `config_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomJsonImportConfig {
    pub url: String,
    #[serde(default = "default_custom_json_media_type")]
    pub default_media_type: MediaType,
    /// Optional HTTP header name for the encrypted secret (e.g. `Authorization` or `X-Api-Key`).
    #[serde(default)]
    pub auth_header_name: Option<String>,
    /// Maximum items to pull per sync (defaults to 200, clamped `1..=500`).
    #[serde(default = "default_custom_json_limit")]
    pub limit: u32,
}

fn default_custom_json_media_type() -> MediaType {
    MediaType::Movie
}

fn default_custom_json_limit() -> u32 {
    200
}

impl Default for CustomJsonImportConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            default_media_type: default_custom_json_media_type(),
            auth_header_name: None,
            limit: default_custom_json_limit(),
        }
    }
}

impl CustomJsonImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Custom JSON import list limit must be at least 1");
        }
        let _ = validate_feed_url(&self.url, false)?;
        if let Some(name) = self
            .auth_header_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let _ = validate_custom_auth_header_name(name)?;
        }
        Ok(())
    }

    pub fn resolved_auth_header_name(&self) -> &str {
        self.auth_header_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Authorization")
    }
}

/// [`ImportListProvider`] consuming arbitrary Radarr/Sonarr/StevenLu-compatible JSON endpoints.
pub struct CustomJsonImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: CustomJsonImportConfig,
    auth_header_value: Option<SecretString>,
}

impl CustomJsonImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: CustomJsonImportConfig,
        auth_header_value: Option<SecretString>,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            auth_header_value,
        }
    }

    fn auth_header_pair(&self) -> Option<(&str, &SecretString)> {
        self.auth_header_value
            .as_ref()
            .filter(|s| !s.expose_secret().trim().is_empty())
            .map(|sec| (self.config.resolved_auth_header_name(), sec))
    }

    async fn fetch_json_items(&self, effective_limit: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let bytes = fetch_feed_bytes(
            &self.http,
            &self.resilience,
            &self.config.url,
            FeedFetchOptions {
                provider_label: "custom_json",
                rate_limit_rps: IMPORT_LIST_RATE_LIMIT_RPS,
                accept: "application/json",
                require_https: false,
                allowed_hosts: &[],
                auth_header: self.auth_header_pair(),
                max_bytes: MAX_IMPORT_LIST_RESPONSE_BYTES,
            },
        )
        .await?;

        parse_custom_json_items_with_truncation(
            &bytes,
            self.config.default_media_type,
            effective_limit,
        )
    }
}

#[async_trait]
impl ImportListProvider for CustomJsonImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::CustomJson
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        self.fetch_json_items(effective_limit).await
    }

    async fn test_connection(&self) -> Result<()> {
        let _ = self.fetch_json_items(5).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum JsonDedupKey {
    Tmdb(MediaType, i32),
    Imdb(MediaType, String),
    Tvdb(MediaType, i32),
    TitleYear(MediaType, String, Option<i32>),
}

fn json_dedup_key(item: &ExternalListItem) -> JsonDedupKey {
    if let Some(tmdb_id) = item.tmdb_id {
        JsonDedupKey::Tmdb(item.media_type, tmdb_id)
    } else if let Some(ref imdb_id) = item.imdb_id {
        JsonDedupKey::Imdb(item.media_type, imdb_id.to_ascii_lowercase())
    } else if let Some(tvdb_id) = item.tvdb_id {
        JsonDedupKey::Tvdb(item.media_type, tvdb_id)
    } else {
        JsonDedupKey::TitleYear(
            item.media_type,
            item.title.trim().to_ascii_lowercase(),
            item.year,
        )
    }
}

/// Parses a Custom JSON payload (top-level array or `{items|results|movies|shows|series|data}`
/// wrapper, with optional UTF-8 BOM) into deduplicated [`ExternalListItem`]s.
pub fn parse_custom_json_items(
    bytes: &[u8],
    default_media_type: MediaType,
    max_items: usize,
) -> Result<Vec<ExternalListItem>> {
    Ok(parse_custom_json_items_with_truncation(bytes, default_media_type, max_items)?.items)
}

/// Parses a Custom JSON payload returning both deduplicated items and whether entry/limit caps truncated the feed.
pub fn parse_custom_json_items_with_truncation(
    bytes: &[u8],
    default_media_type: MediaType,
    max_items: usize,
) -> Result<ImportListFetchResult> {
    let clean_bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let root: Value =
        serde_json::from_slice(clean_bytes).context("Invalid Custom JSON feed payload")?;
    let (array, envelope_fallback_mt) = match &root {
        Value::Array(arr) => (arr, default_media_type),
        Value::Object(obj) => [
            ("items", None),
            ("results", None),
            ("movies", Some(MediaType::Movie)),
            ("shows", Some(MediaType::Series)),
            ("series", Some(MediaType::Series)),
            ("data", None),
        ]
        .iter()
        .find_map(|(key, inferred)| {
            obj.get(*key)
                .and_then(Value::as_array)
                .map(|arr| (arr, inferred.unwrap_or(default_media_type)))
        })
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Custom JSON object must contain an array under 'items', 'results', 'movies', 'shows', 'series', or 'data'"
            )
        })?,
        _ => bail!("Custom JSON feed must be a JSON array or an object containing an item array"),
    };

    let limit = max_items.clamp(1, 500);
    let mut items = Vec::with_capacity(array.len().min(limit));
    let mut seen: HashSet<JsonDedupKey> = HashSet::new();
    let mut truncated = array.len() > MAX_SCANNED_JSON_ENTRIES;

    for entry in array.iter().take(MAX_SCANNED_JSON_ENTRIES) {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if let Some(item) =
            parse_json_item_object(obj, envelope_fallback_mt, items.len() as i32 + 1)
            && seen.insert(json_dedup_key(&item))
        {
            if items.len() >= limit {
                truncated = true;
                break;
            }
            items.push(item);
        }
    }

    Ok(ImportListFetchResult::new(items, truncated))
}

fn parse_json_item_object(
    obj: &Map<String, Value>,
    default_media_type: MediaType,
    rank: i32,
) -> Option<ExternalListItem> {
    let media_type = extract_str(obj, &["mediaType", "media_type", "mediatype", "type"])
        .and_then(|s| match s.to_ascii_lowercase().as_str() {
            "movie" | "movies" | "film" | "films" => Some(MediaType::Movie),
            "series" | "show" | "shows" | "tv" | "tvshow" | "tv_show" | "tv show"
            | "tv shows" | "tv series" => Some(MediaType::Series),
            "anime" => Some(MediaType::Anime),
            _ => None,
        })
        .unwrap_or(default_media_type);

    let tvdb_id = extract_positive_i32(obj, &["tvdbId", "tvdb_id", "tvdb"]);

    let mut imdb_id = extract_str(obj, &["imdbId", "imdb_id", "imdb"])
        .and_then(|s| parse_leading_imdb_id(s.trim()));

    let mut tmdb_id = extract_positive_i32(obj, &["tmdbId", "tmdb_id", "tmdb"]);
    if let Some(raw_id) = obj.get("id") {
        if imdb_id.is_none()
            && let Some(s) = raw_id.as_str()
            && let Some(tt) = parse_leading_imdb_id(s.trim())
        {
            imdb_id = Some(tt);
        } else if tmdb_id.is_none() && tvdb_id.is_none() {
            // Radarr Custom Lists and TMDB-shaped feeds put the TMDB ID in `id`; avoid treating
            // local row counters as TMDB IDs when a Sonarr-style `tvdbId` is already present.
            if let Some(n) = value_to_positive_i32(raw_id) {
                tmdb_id = Some(n);
            }
        }
    }

    let title = extract_str(obj, &["title", "name", "original_title", "original_name"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let has_any_id = tmdb_id.is_some() || imdb_id.is_some() || tvdb_id.is_some();
    if title.is_none() && !has_any_id {
        return None;
    }

    let year = extract_year(obj);
    let poster_url = extract_poster_url(obj);
    let overview = extract_str(obj, &["overview", "description", "summary"])
        .map(|s| s.trim().chars().take(MAX_OVERVIEW_CHARS).collect::<String>())
        .filter(|s| !s.is_empty());
    let score = extract_score(obj);

    Some(ExternalListItem {
        rank,
        media_type,
        tmdb_id,
        imdb_id,
        tvdb_id,
        anilist_id: None,
        mal_id: None,
        title: title.unwrap_or_else(|| "Untitled".to_string()),
        year,
        poster_url,
        overview,
        score,
    })
}

fn extract_str<'a>(obj: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
}

fn value_to_positive_i32(val: &Value) -> Option<i32> {
    if let Some(n) = val.as_i64() {
        return i32::try_from(n).ok().filter(|&v| v > 0);
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && (1.0..=i32::MAX as f64).contains(&f)
    {
        return Some(f as i32);
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse::<i32>().ok().filter(|&v| v > 0);
    }
    None
}

fn extract_positive_i32(obj: &Map<String, Value>, keys: &[&str]) -> Option<i32> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(value_to_positive_i32))
}

fn extract_year(obj: &Map<String, Value>) -> Option<i32> {
    for key in ["year", "release_year", "releaseYear"] {
        if let Some(val) = obj.get(key)
            && let Some(n) = value_to_positive_i32(val)
            && (1880..=2100).contains(&n)
        {
            return Some(n);
        }
    }
    for key in ["release_date", "releaseDate", "first_air_date", "firstAirDate"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str)
            && let Some(head) = s.trim().get(0..4)
            && let Ok(y) = head.parse::<i32>()
            && (1880..=2100).contains(&y)
        {
            return Some(y);
        }
    }
    None
}

fn extract_poster_url(obj: &Map<String, Value>) -> Option<String> {
    for key in ["posterUrl", "poster_url", "poster"] {
        if let Some(raw) = obj.get(key).and_then(Value::as_str)
            && let Some(safe) = sanitize_https_poster_url(raw)
        {
            return Some(safe);
        }
    }
    if let Some(path) = obj.get("poster_path").and_then(Value::as_str) {
        let p = path.trim();
        if p.starts_with('/')
            && !p.starts_with("//")
            && !p.contains("..")
            && !p.chars().any(|c| {
                c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\')
            })
        {
            return sanitize_https_poster_url(&format!("{TMDB_IMAGE_BASE}{p}"));
        }
        return sanitize_https_poster_url(p);
    }
    None
}

fn extract_score(obj: &Map<String, Value>) -> Option<f64> {
    for key in ["score", "rating", "vote_average", "voteAverage"] {
        if let Some(val) = obj.get(key) {
            let num = val
                .as_f64()
                .or_else(|| val.as_str().and_then(|s| s.trim().parse::<f64>().ok()));
            if let Some(v) = num
                && v.is_finite()
                && v > 0.0
            {
                let normalized = if v <= 10.0 { v * 10.0 } else { v };
                return Some(normalized.clamp(0.0, 100.0));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use wiremock::matchers::{header, header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::is_ssrf_blocked_error;

    use super::*;

    #[tokio::test]
    async fn custom_json_parses_radarr_and_stevenlu_formats_with_auth_header_and_429() {
        let srv = MockServer::start().await;

        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/radarr.json"))
            .and(header("X-Api-Key", "custom-secret-999"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_c.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(429).insert_header("Retry-After", "0")
                } else {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!([
                        {
                            "id": 603,
                            "title": "The Matrix",
                            "imdb_id": "tt0133093",
                            "release_year": 1999,
                            "poster_url": "https://image.tmdb.org/t/p/w500/matrix.jpg",
                            "rating": 8.7
                        },
                        {
                            "tvdbId": 371980,
                            "name": "Severance",
                            "mediaType": "series",
                            "year": 2022,
                            "score": 88
                        }
                    ]))
                }
            })
            .mount(&srv)
            .await;

        // StevenLu-style wrapped envelope without TMDB IDs (IMDb + release_date only)
        Mock::given(method("GET"))
            .and(path("/stevenlu.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "movies": [
                    {
                        "title": "Oppenheimer",
                        "imdb_id": "tt15398776",
                        "poster_url": "https://image.tmdb.org/t/p/w500/opp.jpg",
                        "release_date": "2023-07-19"
                    }
                ]
            })))
            .mount(&srv)
            .await;

        let resilience = HttpResilience::with_retry_delays(
            Duration::from_millis(1),
            Duration::from_millis(50),
            2,
        );
        let radarr_provider = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience.clone(),
            CustomJsonImportConfig {
                url: format!("{}/radarr.json", srv.uri()),
                default_media_type: MediaType::Movie,
                auth_header_name: Some("X-Api-Key".to_string()),
                limit: 50,
            },
            Some(SecretString::from("custom-secret-999".to_string())),
        );
        let items = radarr_provider.fetch_items(50).await.unwrap().items;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].tmdb_id, Some(603));
        assert_eq!(items[0].imdb_id.as_deref(), Some("tt0133093"));
        assert_eq!(items[0].year, Some(1999));
        assert!((items[0].score.unwrap() - 87.0).abs() < 0.01);
        assert_eq!(items[1].media_type, MediaType::Series);
        assert_eq!(items[1].tvdb_id, Some(371980));
        assert_eq!(items[1].tmdb_id, None);

        let stevenlu = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            resilience,
            CustomJsonImportConfig {
                url: format!("{}/stevenlu.json", srv.uri()),
                default_media_type: MediaType::Movie,
                auth_header_name: None,
                limit: 50,
            },
            None,
        );
        let sl_items = stevenlu.fetch_items(50).await.unwrap().items;
        assert_eq!(sl_items.len(), 1);
        assert_eq!(sl_items[0].title, "Oppenheimer");
        assert_eq!(sl_items[0].imdb_id.as_deref(), Some("tt15398776"));
        assert_eq!(sl_items[0].year, Some(2023));
    }

    #[tokio::test]
    async fn custom_json_blocks_ssrf_caps_4mib_body_and_strips_auth_on_cross_origin_redirect() {
        let srv_a = MockServer::start().await;
        let srv_b = MockServer::start().await;

        // 1. Direct SSRF metadata block
        let ssrf_provider = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomJsonImportConfig {
                url: "http://169.254.169.254/latest/meta-data/".to_string(),
                ..Default::default()
            },
            None,
        );
        assert!(ssrf_provider.fetch_items(10).await.is_err());

        // 2. Redirect to cloud metadata blocked per-hop
        Mock::given(method("GET"))
            .and(path("/redir-meta"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", "http://169.254.169.254/latest/meta-data/"),
            )
            .mount(&srv_a)
            .await;
        let redir_meta = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomJsonImportConfig {
                url: format!("{}/redir-meta", srv_a.uri()),
                ..Default::default()
            },
            None,
        );
        let meta_err = redir_meta.fetch_items(10).await.unwrap_err();
        assert!(
            is_ssrf_blocked_error(meta_err.as_ref())
                || meta_err.to_string().to_ascii_lowercase().contains("metadata"),
            "redirect to metadata must be blocked, got: {meta_err}"
        );

        // 3. Cross-origin redirect MUST strip auth header
        Mock::given(method("GET"))
            .and(path("/redir-other"))
            .and(header("X-Api-Key", "top-secret-header"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/final.json", srv_b.uri())),
            )
            .mount(&srv_a)
            .await;
        Mock::given(method("GET"))
            .and(path("/final.json"))
            .and(header_exists("X-Api-Key"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv_b)
            .await;
        Mock::given(method("GET"))
            .and(path("/final.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                { "tmdbId": 123, "title": "Redirected Film" }
            ])))
            .mount(&srv_b)
            .await;

        let cross_origin = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomJsonImportConfig {
                url: format!("{}/redir-other", srv_a.uri()),
                auth_header_name: Some("X-Api-Key".to_string()),
                ..Default::default()
            },
            Some(SecretString::from("top-secret-header".to_string())),
        );
        let items = cross_origin.fetch_items(10).await.unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].tmdb_id, Some(123));

        // Verify srv_b never saw X-Api-Key
        let srv_b_reqs = srv_b.received_requests().await.unwrap();
        assert_eq!(srv_b_reqs.len(), 1);
        assert!(
            !srv_b_reqs[0].headers.contains_key("x-api-key"),
            "auth header must be stripped on cross-origin redirect"
        );

        // 4. Body size cap (> 4 MiB) rejected without OOM
        let huge_body = vec![b' '; MAX_IMPORT_LIST_RESPONSE_BYTES + 1024];
        Mock::given(method("GET"))
            .and(path("/huge.json"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(huge_body))
            .mount(&srv_a)
            .await;
        let huge_provider = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomJsonImportConfig {
                url: format!("{}/huge.json", srv_a.uri()),
                ..Default::default()
            },
            None,
        );
        let err = huge_provider.fetch_items(10).await.unwrap_err().to_string();
        assert!(
            err.contains("exceeded"),
            "expected 4 MiB body cap error, got: {err}"
        );

        // 5. Secret redaction on error path (query token + custom header secret + literal path token)
        Mock::given(method("GET"))
            .and(path("/hdr-secret-xyz/fail"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&srv_a)
            .await;
        let failing = CustomJsonImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            CustomJsonImportConfig {
                url: format!("{}/hdr-secret-xyz/fail?token=query-secret-abc", srv_a.uri()),
                auth_header_name: Some("X-Custom-Auth".to_string()),
                ..Default::default()
            },
            Some(SecretString::from("hdr-secret-xyz".to_string())),
        );
        let err = failing.fetch_items(10).await.unwrap_err().to_string();
        assert!(!err.contains("query-secret-abc"), "query secret leaked: {err}");
        assert!(!err.contains("hdr-secret-xyz"), "header secret leaked: {err}");

        // 6. Plaintext secret keys inside config_json must be rejected loudly
        for bad_key in ["auth_header_value", "secret", "token", "api_key"] {
            let bad_cfg = serde_json::json!({
                "url": "https://lists.example/movies.json",
                bad_key: "plain-secret-value"
            });
            assert!(
                crate::lists::validate_provider_config(
                    ImportListProviderType::CustomJson,
                    &bad_cfg
                )
                .is_err(),
                "custom_json config must reject plaintext '{bad_key}'"
            );
        }
        // 7. UTF-8 BOM, empty-string alias fallback, whole-number float ID, shows envelope, poster_path query rejection
        let bom_payload = b"\xEF\xBB\xBF{\"shows\":[{\"tmdbId\":95396.0,\"title\":\"\",\"name\":\"Severance\",\"poster_path\":\"/bad.jpg?q=1\"}]}";
        let parsed = parse_custom_json_items(bom_payload, MediaType::Movie, 10).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].media_type, MediaType::Series);
        assert_eq!(parsed[0].tmdb_id, Some(95396));
        assert_eq!(parsed[0].title, "Severance");
        assert_eq!(parsed[0].poster_url, None, "poster_path with query string must be rejected");
        assert!(
            CustomJsonImportConfig {
                url: "https://lists.example/a.json".to_string(),
                limit: 0,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}
