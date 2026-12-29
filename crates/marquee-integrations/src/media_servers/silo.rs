//! Silo Media Server native `/api/v2/` adapter.
//!
//! Owns [`SiloMediaServerClient`] implementing [`MediaServerClient`] against Silo's primary web
//! server port (default `:8090`, never Jellyfin-compat `:8096`).
//! Does *not* own Silo external auth or DB persistence (`marquee-core::media_servers`).
//! Invariants: authenticates via `X-API-Key`, validates capabilities JSON object on `test()`,
//! sends `{"mode": "quick"}` (never `"full"`), guards cursor cycles, and redacts `Location`.

use std::collections::{BTreeMap, HashSet};

use anyhow::{Context, Result};
use async_trait::async_trait;
use reqwest::StatusCode;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, read_limited_json, redact_secrets_in_text, redact_url_secrets,
    validate_base_url,
};
use crate::resilience::ClassifiedHttpError;

use super::plex::headers::is_valid_header_token;

use super::{
    ActiveSessionItem, MediaServerClient, MediaServerConfig, MediaServerContext, MediaServerEvent,
    MediaServerTestResult, RemoteLibraryInfo, WatchActivityItem, WatchActivityPage,
    apply_path_mappings,
};

const SILO_ROOTS_PAGE_LIMIT: usize = 200;
const SILO_MAX_ROOT_PAGES: usize = 25;

#[derive(Debug, Deserialize)]
struct SiloRootsPage {
    #[serde(default)]
    items: Vec<SiloLibraryRootItem>,
    #[serde(default)]
    page: Option<SiloCursorPage>,
}

#[derive(Debug, Deserialize)]
struct SiloCursorPage {
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default)]
    has_more: bool,
}

#[derive(Debug, Deserialize)]
struct SiloLibraryRootItem {
    #[serde(default)]
    library_id: Option<Value>,
    #[serde(default)]
    library_name: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    library_type: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    root_path: Option<String>,
    #[serde(default)]
    locations: Vec<String>,
}

fn value_to_id_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn is_safe_library_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Native `/api/v2/` client for Silo Media Server.
#[derive(Clone)]
pub struct SiloMediaServerClient {
    config: MediaServerConfig,
    ctx: MediaServerContext,
}

impl std::fmt::Debug for SiloMediaServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SiloMediaServerClient")
            .field("base_url", &redact_url_secrets(&self.config.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.config.allow_insecure_tls)
            .finish()
    }
}

impl SiloMediaServerClient {
    pub fn new(config: MediaServerConfig, ctx: MediaServerContext) -> Self {
        Self { config, ctx }
    }

    fn validated_base_and_token(&self) -> Result<(String, &str)> {
        let token = self.config.api_token.expose_secret().trim();
        if token.is_empty() {
            return Err(ClassifiedHttpError::permanent(
                "Silo admin API key (sa_...) is required",
            )
            .into());
        }
        if !is_valid_header_token(token) {
            return Err(ClassifiedHttpError::permanent(
                "Silo API key contains invalid HTTP header characters",
            )
            .into());
        }
        let base = validate_base_url(self.config.base_url.trim(), "")
            .map_err(|e| anyhow::Error::new(ClassifiedHttpError::permanent(e.to_string())))?;
        Ok((base, token))
    }

    async fn fetch_library_roots(
        &self,
        client: &reqwest::Client,
        base: &str,
        token: &str,
    ) -> Result<Vec<RemoteLibraryInfo>> {
        let mut grouped: BTreeMap<String, RemoteLibraryInfo> = BTreeMap::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();

        for _ in 0..SILO_MAX_ROOT_PAGES {
            let mut req = client
                .get(format!("{base}/api/v2/libraries/roots"))
                .header("Accept", "application/json")
                .header("X-API-Key", token)
                .query(&[("limit", SILO_ROOTS_PAGE_LIMIT.to_string())]);
            if let Some(ref c) = cursor {
                req = req.query(&[("cursor", c.as_str())]);
            }

            let res = req
                .send()
                .await
                .map_err(|e| e.without_url())
                .context("Failed to fetch Silo library roots")?;

            if !res.status().is_success() {
                return Err(ClassifiedHttpError::from_status_and_headers(
                    res.status(),
                    res.headers(),
                    format!("Silo /api/v2/libraries/roots returned HTTP {}", res.status()),
                )
                .into());
            }

            let body: SiloRootsPage = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
                .await
                .context("Invalid JSON from Silo /api/v2/libraries/roots")?;

            for item in body.items {
                let Some(lib_id) = value_to_id_string(item.library_id.as_ref()) else {
                    continue;
                };
                let lib_name = item
                    .library_name
                    .or(item.name)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Library {lib_id}"));
                let media_type = item
                    .media_type
                    .or(item.library_type)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "mixed".to_string());

                let entry = grouped
                    .entry(lib_id.clone())
                    .or_insert_with(|| RemoteLibraryInfo {
                        id: lib_id,
                        name: lib_name,
                        media_type,
                        locations: Vec::new(),
                    });

                for candidate in item
                    .path
                    .into_iter()
                    .chain(item.root_path)
                    .chain(item.locations)
                {
                    let trimmed = candidate.trim();
                    if !trimmed.is_empty() && !entry.locations.iter().any(|l| l == trimmed) {
                        entry.locations.push(trimmed.to_string());
                    }
                }
            }

            let next_cursor = body.page.and_then(|p| {
                if p.has_more {
                    p.next_cursor
                        .map(|c| c.trim().to_string())
                        .filter(|c| !c.is_empty())
                } else {
                    None
                }
            });
            match next_cursor {
                Some(c) if seen_cursors.insert(c.clone()) => cursor = Some(c),
                _ => break,
            }
        }

        Ok(grouped.into_values().collect())
    }

    async fn load_cached_roots(
        &self,
        client: &reqwest::Client,
        base: &str,
        token: &str,
    ) -> Result<Vec<RemoteLibraryInfo>> {
        if let Some(ref cache) = self.ctx.section_cache {
            if let Some(cached) = cache.get_sections(base).await {
                return Ok(cached);
            }
            let fetched = self.fetch_library_roots(client, base, token).await?;
            cache.put_sections(base, fetched.clone()).await;
            return Ok(fetched);
        }
        self.fetch_library_roots(client, base, token).await
    }

    async fn trigger_quick_refresh(
        &self,
        client: &reqwest::Client,
        base: &str,
        token: &str,
        lib: &RemoteLibraryInfo,
    ) -> Result<Option<String>> {
        if !is_safe_library_id(&lib.id) {
            return Err(ClassifiedHttpError::permanent(format!(
                "Invalid Silo library ID '{}' returned by server",
                lib.id
            ))
            .into());
        }

        let res = client
            .post(format!("{base}/api/v2/libraries/{}/refresh-metadata", lib.id))
            .header("Accept", "application/json")
            .header("X-API-Key", token)
            .json(&json!({ "mode": "quick" }))
            .send()
            .await
            .map_err(|e| e.without_url())
            .with_context(|| format!("Failed to trigger Silo quick refresh for '{}'", lib.name))?;

        let status = res.status();
        if status == StatusCode::ACCEPTED || status.is_success() {
            let job_location = res
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    let clean: String = raw
                        .chars()
                        .filter(|c| !c.is_control())
                        .collect::<String>();
                    let scrubbed = redact_secrets_in_text(&clean).replace(token, "[REDACTED]");
                    scrubbed.chars().take(256).collect::<String>()
                });
            return Ok(job_location);
        }

        Err(ClassifiedHttpError::from_status_and_headers(
            status,
            res.headers(),
            format!(
                "Silo quick refresh for '{}' returned HTTP {status}",
                lib.name
            ),
        )
        .into())
    }

    async fn refresh_inner(&self, mapped_path: Option<&str>) -> Result<String> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        let libraries = self.load_cached_roots(&client, &base, token).await?;
        if libraries.is_empty() {
            return Ok("No Silo libraries discovered to refresh".to_string());
        }

        let mut acquired_fallback = false;
        let targets: Vec<&RemoteLibraryInfo> =
            if let Some(raw_path) = mapped_path.map(str::trim).filter(|s| !s.is_empty()) {
                let norm_path = raw_path.replace('\\', "/").to_ascii_lowercase();
                let mut best_len = 0usize;
                let mut matched: Vec<&RemoteLibraryInfo> = Vec::new();
                for lib in &libraries {
                    let lib_best = lib
                        .locations
                        .iter()
                        .filter_map(|loc| {
                            let norm_loc = loc.replace('\\', "/").to_ascii_lowercase();
                            if norm_loc == "/" {
                                norm_path.starts_with('/').then_some(1usize)
                            } else {
                                let loc_trim = norm_loc.trim_end_matches('/');
                                (!loc_trim.is_empty()
                                    && (norm_path == loc_trim
                                        || norm_path.starts_with(&format!("{loc_trim}/"))))
                                .then_some(loc_trim.len())
                            }
                        })
                        .max();
                    if let Some(len) = lib_best {
                        if len > best_len {
                            best_len = len;
                            matched.clear();
                            matched.push(lib);
                        } else if len == best_len {
                            matched.push(lib);
                        }
                    }
                }

                if !matched.is_empty() {
                    matched
                } else {
                    tracing::warn!(
                        mapped_path = %raw_path,
                        library_count = libraries.len(),
                        "Silo path did not match any configured library root; falling back to rate-limited quick refresh of all libraries"
                    );
                    if let Some(ref cache) = self.ctx.section_cache {
                        if !cache.try_acquire_full_scan_fallback(&base).await {
                            return Ok(
                                "Skipped redundant Silo full-library quick refresh fallback (rate-limited within 5m window); verify path mappings"
                                    .to_string(),
                            );
                        }
                        acquired_fallback = true;
                    }
                    libraries.iter().collect()
                }
            } else {
                libraries.iter().collect()
            };

        let mut refreshed_names = Vec::with_capacity(targets.len());
        let mut job_locations = Vec::new();
        for lib in targets {
            let loc = match self.trigger_quick_refresh(&client, &base, token, lib).await {
                Ok(l) => l,
                Err(err) => {
                    if acquired_fallback
                        && refreshed_names.is_empty()
                        && let Some(ref cache) = self.ctx.section_cache
                    {
                        cache.clear_full_scan_fallback(&base).await;
                    }
                    return Err(err);
                }
            };
            refreshed_names.push(lib.name.as_str());
            if let Some(j) = loc {
                job_locations.push(j);
            }
        }

        if job_locations.is_empty() {
            Ok(format!(
                "Triggered Silo quick refresh for [{}]",
                refreshed_names.join(", ")
            ))
        } else {
            Ok(format!(
                "Triggered Silo quick refresh for [{}] ({})",
                refreshed_names.join(", "),
                job_locations.join(", ")
            ))
        }
    }
}

#[async_trait]
impl MediaServerClient for SiloMediaServerClient {
    async fn test(&self) -> Result<MediaServerTestResult> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        // 1. Lightweight unauthenticated liveness check on `/api/v1/health`.
        let health_res = client
            .get(format!("{base}/api/v1/health"))
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to connect to Silo Media Server (/api/v1/health)")?;

        if !health_res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                health_res.status(),
                health_res.headers(),
                format!("Silo /api/v1/health returned HTTP {}", health_res.status()),
            )
            .into());
        }

        let health_json: Value = read_limited_json(health_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .unwrap_or(Value::Null);

        let server_name = health_json
            .get("server_name")
            .or_else(|| health_json.get("name"))
            .or_else(|| health_json.get("service"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Silo Media Server")
            .to_string();
        let server_version = health_json
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("v2")
            .to_string();
        let machine_id = health_json
            .get("server_id")
            .or_else(|| health_json.get("machine_id"))
            .or_else(|| health_json.get("instance_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // 2. Verify admin API key authentication against `/api/v2/libraries/capabilities`.
        let cap_res = client
            .get(format!("{base}/api/v2/libraries/capabilities"))
            .header("Accept", "application/json")
            .header("X-API-Key", token)
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to query Silo /api/v2/libraries/capabilities")?;

        if !cap_res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                cap_res.status(),
                cap_res.headers(),
                format!(
                    "Silo /api/v2/libraries/capabilities returned HTTP {}",
                    cap_res.status()
                ),
            )
            .into());
        }
        let cap_json: Value = read_limited_json(cap_res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| {
                ClassifiedHttpError::permanent(format!(
                    "Invalid JSON from Silo /api/v2/libraries/capabilities: {e}"
                ))
            })?;
        if !cap_json.is_object() {
            return Err(ClassifiedHttpError::permanent(
                "Silo /api/v2/libraries/capabilities did not return a JSON object",
            )
            .into());
        }

        // 3. Paginate library roots to populate RemoteLibraryInfo list.
        let libraries = self.fetch_library_roots(&client, &base, token).await?;
        if let Some(ref cache) = self.ctx.section_cache {
            cache.put_sections(&base, libraries.clone()).await;
        }

        Ok(MediaServerTestResult {
            server_name,
            server_version,
            machine_id,
            libraries,
        })
    }

    async fn refresh_path(&self, path: &str, _event: MediaServerEvent) -> Result<String> {
        let mapped = apply_path_mappings(path, &self.config.path_mappings);
        self.refresh_inner(Some(mapped.as_str())).await
    }

    async fn refresh_all(&self) -> Result<String> {
        self.refresh_inner(None).await
    }

    async fn fetch_active_sessions(&self) -> Result<Vec<ActiveSessionItem>> {
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;
        let res = client
            .get(format!("{base}/api/v2/sessions"))
            .header("X-API-Key", token)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| e.without_url())
            .context("Failed to fetch Silo /api/v2/sessions")?;
        if matches!(res.status(), StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED) {
            return Ok(Vec::new());
        }
        if !res.status().is_success() {
            return Err(ClassifiedHttpError::from_status_and_headers(
                res.status(),
                res.headers(),
                format!("Silo /api/v2/sessions returned HTTP {}", res.status()),
            )
            .into());
        }
        let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        let rows = body
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| body.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut out = Vec::new();
        for row in rows {
            let raw_type = row
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("movie")
                .to_ascii_lowercase();
            let media_type = if raw_type == "episode" {
                "episode"
            } else {
                "movie"
            };
            out.push(ActiveSessionItem {
                external_account_key: value_to_id_string(row.get("user_id")),
                media_type: media_type.to_string(),
                tmdb_id: row
                    .get("tmdb_id")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                tvdb_id: row
                    .get("tvdb_id")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                imdb_id: row
                    .get("imdb_id")
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("tt"))
                    .map(str::to_string),
                season_number: row
                    .get("season_number")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                episode_number: row
                    .get("episode_number")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
            });
        }
        Ok(out)
    }

    async fn fetch_watch_activity(
        &self,
        watermark_epoch: Option<i64>,
        _include_full_reconcile: bool,
    ) -> Result<WatchActivityPage> {
        const MAX_WATCH_PAGES: usize = 50;
        let (base, token) = self.validated_base_and_token()?;
        let client = self
            .ctx
            .http
            .get_or_build_no_redirects(self.config.allow_insecure_tls, None)
            .await?;

        let mut items = Vec::new();
        let mut max_epoch = watermark_epoch;
        let mut cursor: Option<String> = None;
        let mut truncated = false;

        for page_idx in 0..MAX_WATCH_PAGES {
            let mut url = format!("{base}/api/v2/watch-history?limit=200");
            if let Some(wm) = watermark_epoch {
                url.push_str(&format!("&since_epoch={wm}"));
            }
            if let Some(ref cur) = cursor {
                let enc: String = url::form_urlencoded::byte_serialize(cur.as_bytes()).collect();
                url.push_str(&format!("&cursor={enc}"));
            }
            let res = client
                .get(&url)
                .header("X-API-Key", token)
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| e.without_url())
                .context("Failed to fetch Silo /api/v2/watch-history")?;
            // Fail closed on 404/501 so Gate 1 never treats an unsupported endpoint as empty healthy sync.
            if !res.status().is_success() {
                return Err(ClassifiedHttpError::from_status_and_headers(
                    res.status(),
                    res.headers(),
                    format!("Silo /api/v2/watch-history returned HTTP {}", res.status()),
                )
                .into());
            }
            let body: Value = read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
            let rows = body
                .get("items")
                .and_then(Value::as_array)
                .or_else(|| body.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for row in rows {
                let last_watched_at = row
                    .get("last_watched_at")
                    .and_then(Value::as_str)
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|d| d.to_utc());
                if let Some(dt) = last_watched_at {
                    let ep = dt.timestamp();
                    max_epoch = Some(max_epoch.map_or(ep, |prev| prev.max(ep)));
                }
                let raw_type = row
                    .get("media_type")
                    .and_then(Value::as_str)
                    .unwrap_or("movie")
                    .to_ascii_lowercase();
                let media_type = if raw_type == "episode" {
                    "episode"
                } else {
                    "movie"
                };
                items.push(WatchActivityItem {
                    external_account_key: value_to_id_string(row.get("user_id"))
                        .unwrap_or_else(|| "default".to_string()),
                    media_type: media_type.to_string(),
                    tmdb_id: row
                        .get("tmdb_id")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    tvdb_id: row
                        .get("tvdb_id")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    imdb_id: row
                        .get("imdb_id")
                        .and_then(Value::as_str)
                        .filter(|s| s.starts_with("tt"))
                        .map(str::to_string),
                    season_number: row
                        .get("season_number")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    episode_number: row
                        .get("episode_number")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok()),
                    play_count: row
                        .get("play_count")
                        .and_then(Value::as_i64)
                        .and_then(|v| i32::try_from(v).ok())
                        .unwrap_or(1),
                    in_progress: row
                        .get("in_progress")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    last_watched_at,
                });
            }
            let has_more = body
                .pointer("/page/has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !has_more {
                break;
            }
            let next_cur = body
                .pointer("/page/next_cursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            match next_cur {
                Some(nc) if page_idx + 1 < MAX_WATCH_PAGES && Some(&nc) != cursor.as_ref() => {
                    cursor = Some(nc);
                }
                _ => {
                    truncated = true;
                    break;
                }
            }
        }
        Ok(WatchActivityPage {
            items,
            max_history_epoch: max_epoch,
            did_full_reconcile: false,
            truncated,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use marquee_domain::MediaServerType;
    use secrecy::SecretString;
    use wiremock::matchers::{body_json, header, method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;
    use crate::media_servers::{MediaServerSectionCache, PathMapping};

    use super::*;

    fn build_silo_client(base_url: String, api_key: &str, mappings: Vec<PathMapping>) -> SiloMediaServerClient {
        SiloMediaServerClient::new(
            MediaServerConfig {
                server_type: MediaServerType::Silo,
                base_url,
                api_token: SecretString::from(api_key.to_string()),
                allow_insecure_tls: false,
                path_mappings: mappings,
            },
            MediaServerContext::new(HttpClientFactory::new_default(), "marquee-test-id")
                .with_section_cache(MediaServerSectionCache::new()),
        )
    }

    #[tokio::test]
    async fn silo_test_paginates_roots_and_refresh_uses_quick_mode_with_202_accepted() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/v1/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "ok",
                "server_name": "Living Room Silo",
                "version": "2.3.1",
                "server_id": "silo-uuid-01"
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/capabilities"))
            .and(header("X-API-Key", "sa_super_secret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "realtime_monitoring": true,
                "trickplay": true
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/roots"))
            .and(header("X-API-Key", "sa_super_secret"))
            .and(query_param("limit", "200"))
            .and(query_param_is_missing("cursor"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "library_id": "lib-movies",
                    "library_name": "Movies",
                    "media_type": "movie",
                    "root_path": "/srv/media/movies"
                }],
                "page": { "has_more": true, "next_cursor": "cur_page_2" }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/roots"))
            .and(header("X-API-Key", "sa_super_secret"))
            .and(query_param("limit", "200"))
            .and(query_param("cursor", "cur_page_2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "library_id": "lib-tv",
                    "library_name": "TV Shows",
                    "media_type": "series",
                    "root_path": "/srv/media/tv"
                }],
                "page": { "has_more": false, "next_cursor": null }
            })))
            .mount(&srv)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2/libraries/lib-movies/refresh-metadata"))
            .and(header("X-API-Key", "sa_super_secret"))
            .and(body_json(json!({ "mode": "quick" })))
            .respond_with(
                ResponseTemplate::new(202)
                    .insert_header("Location", "/api/v2/library-jobs/job-99")
                    .insert_header("Retry-After", "5")
                    .set_body_json(json!({ "job_id": "job-99" })),
            )
            .expect(1)
            .mount(&srv)
            .await;

        let client = build_silo_client(
            srv.uri(),
            "sa_super_secret",
            vec![PathMapping {
                local_prefix: "/data".to_string(),
                remote_prefix: "/srv/media".to_string(),
            }],
        );

        let test_res = client.test().await.expect("Silo test succeeds");
        assert_eq!(test_res.server_name, "Living Room Silo");
        assert_eq!(test_res.server_version, "2.3.1");
        assert_eq!(test_res.machine_id.as_deref(), Some("silo-uuid-01"));
        assert_eq!(test_res.libraries.len(), 2);

        let refresh_msg = client
            .refresh_path("/data/movies/Dune (2021)/Dune.mkv", MediaServerEvent::Import)
            .await
            .expect("Silo targeted quick refresh succeeds");
        assert!(refresh_msg.contains("Movies"));
        assert!(refresh_msg.contains("/api/v2/library-jobs/job-99"));
    }

    #[tokio::test]
    async fn silo_classifies_401_permanent_and_429_retry_after_and_redacts_debug() {
        let srv = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/api/v1/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "ok" })))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/capabilities"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&srv)
            .await;

        let client = build_silo_client(srv.uri(), "sa_never_log_this_key", vec![]);
        let dbg = format!("{client:?}");
        assert!(!dbg.contains("sa_never_log_this_key"));

        let err = client.test().await.unwrap_err();
        let classified = err
            .downcast_ref::<ClassifiedHttpError>()
            .expect("must classify 401");
        assert!(classified.permanent);
        assert!(!err.to_string().contains("sa_never_log_this_key"));

        // Verify 429 + Retry-After on refresh is classified as transient with retry_after.
        let srv_rl = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/roots"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "items": [{
                    "library_id": "1",
                    "library_name": "Movies",
                    "root_path": "/media/movies"
                }],
                "page": { "has_more": false }
            })))
            .mount(&srv_rl)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2/libraries/1/refresh-metadata"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "12"))
            .mount(&srv_rl)
            .await;

        let rl_client = build_silo_client(srv_rl.uri(), "sa_key", vec![]);
        let rl_err = rl_client.refresh_all().await.unwrap_err();
        let rl_classified = rl_err
            .downcast_ref::<ClassifiedHttpError>()
            .expect("must classify 429");
        assert!(!rl_classified.permanent);
        assert_eq!(rl_classified.retry_after, Some(Duration::from_secs(12)));

        // Non-object JSON on `/api/v2/libraries/capabilities` must fail `test()`.
        let bad_srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "ok" })))
            .mount(&bad_srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/libraries/capabilities"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!(["not-an-object"])))
            .mount(&bad_srv)
            .await;
        let bad_client = build_silo_client(bad_srv.uri(), "sa_key", vec![]);
        let bad_err = bad_client.test().await.unwrap_err();
        assert!(bad_err.downcast_ref::<ClassifiedHttpError>().unwrap().permanent);
    }

    #[tokio::test]
    async fn silo_watch_activity_fails_closed_on_404() {
        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v2/watch-history"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v2/sessions"))
            .respond_with(ResponseTemplate::new(501))
            .mount(&srv)
            .await;
        let client = build_silo_client(srv.uri(), "sa_key", vec![]);
        let err = client.fetch_watch_activity(None, false).await.unwrap_err();
        assert!(
            err.to_string().contains("404"),
            "expected fail-closed 404 error, got: {err}"
        );
        let sessions = client.fetch_active_sessions().await.unwrap();
        assert!(sessions.is_empty());
    }
}
