//! Simkl OAuth import list provider adapter (`api.simkl.com/sync/all-items`).
//!
//! Owns [`SimklImportConfig`], [`SimklListKind`], [`SimklMediaScope`], and
//! [`SimklImportListProvider`] implementing [`ImportListProvider`]. Does *not* own OAuth PIN flow
//! (`lists::relay_oauth`) or DB persistence (`marquee-core::import_lists`).
//! Invariants: emits 0..100 scores, interleaves buckets on `All`, dedups including `anilist_id`,
//! and reports `truncated` when any bucket exceeds the cap.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, deserialize_null_default, is_ssrf_blocked_error,
    read_limited_bytes, validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::{CircuitBreakerOpenError, ClassifiedHttpError, HttpResilience};

use super::http_fetch::scrub_secret_text;
use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

pub const DEFAULT_SIMKL_BASE_URL: &str = "https://api.simkl.com";
const SIMKL_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SimklListKind {
    #[default]
    #[serde(alias = "watchlist")]
    PlanToWatch,
    Watching,
    Completed,
    Hold,
    Dropped,
    All,
}

impl SimklListKind {
    fn api_segment(self) -> Option<&'static str> {
        match self {
            Self::PlanToWatch => Some("plantowatch"),
            Self::Watching => Some("watching"),
            Self::Completed => Some("completed"),
            Self::Hold => Some("hold"),
            Self::Dropped => Some("dropped"),
            Self::All => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SimklMediaScope {
    #[default]
    All,
    Movies,
    Shows,
    Anime,
}

impl SimklMediaScope {
    fn api_segment(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Movies => Some("movies"),
            Self::Shows => Some("shows"),
            Self::Anime => Some("anime"),
        }
    }
}

/// Provider-specific configuration stored in `import_lists.config_json` for Simkl.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimklImportConfig {
    #[serde(default)]
    pub list_kind: SimklListKind,
    #[serde(default)]
    pub media_scope: SimklMediaScope,
    #[serde(default = "default_simkl_limit")]
    pub limit: u32,
}

fn default_simkl_limit() -> u32 {
    200
}

impl Default for SimklImportConfig {
    fn default() -> Self {
        Self {
            list_kind: SimklListKind::PlanToWatch,
            media_scope: SimklMediaScope::All,
            limit: default_simkl_limit(),
        }
    }
}

impl SimklImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("Simkl import list limit must be at least 1");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct RawSimklAllItems {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    movies: Vec<RawSimklEntry>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    shows: Vec<RawSimklEntry>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    anime: Vec<RawSimklEntry>,
}

#[derive(Debug, Deserialize)]
struct RawSimklEntry {
    #[serde(default)]
    movie: Option<RawSimklMedia>,
    #[serde(default)]
    show: Option<RawSimklMedia>,
    #[serde(default)]
    user_rating: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawSimklMedia {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    ids: RawSimklIds,
}

#[derive(Debug, Default, Deserialize)]
struct RawSimklIds {
    #[serde(default, deserialize_with = "deserialize_opt_i32_from_str_or_num")]
    tmdb: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_from_str_or_num")]
    tvdb: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_from_str_or_num")]
    mal: Option<i32>,
    #[serde(default, deserialize_with = "deserialize_opt_i32_from_str_or_num")]
    anilist: Option<i32>,
    #[serde(default)]
    imdb: Option<String>,
}

fn deserialize_opt_i32_from_str_or_num<'de, D>(de: D) -> std::result::Result<Option<i32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(de)?;
    Ok(match val {
        Some(serde_json::Value::Number(n)) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        Some(serde_json::Value::String(s)) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
    .filter(|&v| v > 0))
}

/// [`ImportListProvider`] fetching a user's Simkl watchlist / watching / completed items.
pub struct SimklImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: SimklImportConfig,
    access_token: Option<SecretString>,
    client_id: Option<SecretString>,
    base_url: String,
}

impl SimklImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: SimklImportConfig,
        access_token: Option<SecretString>,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            access_token,
            client_id: None,
            base_url: DEFAULT_SIMKL_BASE_URL.to_string(),
        }
    }

    pub fn with_client_id(mut self, client_id: Option<SecretString>) -> Self {
        self.client_id = client_id.filter(|c| !c.expose_secret().trim().is_empty());
        self
    }

    pub fn with_base_url(mut self, base_url: Option<String>) -> Result<Self> {
        if let Some(raw) = base_url.filter(|s| !s.trim().is_empty()) {
            let valid = validate_base_url(&raw, DEFAULT_SIMKL_BASE_URL)
                .context("Invalid Simkl base URL")?;
            self.base_url = valid.trim_end_matches('/').to_string();
        }
        Ok(self)
    }

    fn require_token(&self) -> Result<&str> {
        self.access_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("Simkl account is not connected (click Sign in with Simkl)")
            })
    }

    fn build_endpoint_path(&self) -> String {
        match (self.config.media_scope.api_segment(), self.config.list_kind.api_segment()) {
            (Some(mt), Some(st)) => format!("/sync/all-items/{mt}/{st}"),
            (Some(mt), None) => format!("/sync/all-items/{mt}"),
            (None, Some(st)) => format!("/sync/all-items/{st}"),
            (None, None) => "/sync/all-items".to_string(),
        }
    }

    async fn fetch_authed(&self, path: &str) -> Result<reqwest::Response> {
        let token = self.require_token()?.to_string();
        let client_id = self
            .client_id
            .as_ref()
            .map(|c| c.expose_secret().trim().to_string())
            .filter(|c| !c.is_empty());
        let url = format!("{}{}", self.base_url, path);
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = send_with_resilience(&self.resilience, "simkl", || {
            let mut req = client
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .bearer_auth(&token)
                .timeout(SIMKL_TIMEOUT);
            if let Some(ref cid) = client_id {
                req = req.header("simkl-api-key", cid);
            }
            req
        })
        .await
        .map_err(|e| {
            if is_ssrf_blocked_error(e.as_ref())
                || e.downcast_ref::<CircuitBreakerOpenError>().is_some()
                || e.downcast_ref::<ClassifiedHttpError>().is_some()
            {
                e
            } else {
                anyhow::anyhow!(
                    "Simkl fetch failed: {}",
                    scrub_secret_text(&e.to_string(), self.access_token.as_ref())
                )
            }
        })?;

        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(anyhow::Error::new(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!(
                    "Simkl rejected the OAuth token (HTTP {}) — please reconnect Simkl",
                    status.as_u16()
                ),
            )));
        }
        if !status.is_success() {
            return Err(anyhow::Error::new(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("Simkl returned HTTP {}", status.as_u16()),
            )));
        }
        Ok(res)
    }

    async fn fetch_raw(&self) -> Result<RawSimklAllItems> {
        let path = self.build_endpoint_path();
        let res = self.fetch_authed(&path).await?;
        let bytes = read_limited_bytes(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice(&bytes).context("Failed parsing Simkl all-items JSON")
    }
}

fn is_valid_imdb_id(raw: &str) -> bool {
    raw.len() >= 7
        && raw.starts_with("tt")
        && raw[2..].bytes().all(|b| b.is_ascii_digit())
}

type SimklDedupKey = (MediaType, Option<i32>, Option<i32>, Option<i32>, Option<i32>, String);

fn convert_simkl_entries(
    entries: Vec<RawSimklEntry>,
    mt: MediaType,
    is_movie: bool,
    seen: &mut HashSet<SimklDedupKey>,
) -> Vec<ExternalListItem> {
    let mut bucket = Vec::new();
    for entry in entries {
        let media = if is_movie {
            entry.movie.or(entry.show)
        } else {
            entry.show.or(entry.movie)
        };
        let Some(m) = media else { continue };
        let Some(title) = m
            .title
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let imdb_id = m
            .ids
            .imdb
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| is_valid_imdb_id(s));
        if m.ids.tmdb.is_none()
            && m.ids.tvdb.is_none()
            && imdb_id.is_none()
            && m.ids.mal.is_none()
            && m.ids.anilist.is_none()
        {
            continue;
        }
        let key = (
            mt,
            m.ids.tmdb,
            m.ids.tvdb,
            m.ids.mal,
            m.ids.anilist,
            imdb_id.clone().unwrap_or_default(),
        );
        if !seen.insert(key) {
            continue;
        }
        // Simkl user_rating is 1..=10; scale to 0..=100 for ImportList.min_rating parity.
        let score = entry
            .user_rating
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| (v * 10.0).clamp(0.0, 100.0));
        bucket.push(ExternalListItem {
            rank: 0,
            media_type: mt,
            tmdb_id: m.ids.tmdb,
            imdb_id,
            tvdb_id: m.ids.tvdb,
            anilist_id: m.ids.anilist,
            mal_id: m.ids.mal,
            title,
            year: m.year,
            poster_url: None,
            overview: None,
            score,
        });
    }
    bucket
}

#[async_trait]
impl ImportListProvider for SimklImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::Simkl
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        self.config.validate()?;
        let cap = max_items.min(self.config.limit.clamp(1, 500) as usize);
        if cap == 0 {
            return Ok(ImportListFetchResult::complete(Vec::new()));
        }
        let raw = self.fetch_raw().await?;
        let mut seen = HashSet::new();
        let buckets = [
            convert_simkl_entries(raw.movies, MediaType::Movie, true, &mut seen),
            convert_simkl_entries(raw.shows, MediaType::Series, false, &mut seen),
            convert_simkl_entries(raw.anime, MediaType::Anime, false, &mut seen),
        ];
        let total_available: usize = buckets.iter().map(Vec::len).sum();
        let max_len = buckets.iter().map(Vec::len).max().unwrap_or(0);
        let mut out = Vec::with_capacity(total_available.min(cap));
        'outer: for idx in 0..max_len {
            for bucket in &buckets {
                if let Some(item) = bucket.get(idx) {
                    if out.len() >= cap {
                        break 'outer;
                    }
                    let mut cloned = item.clone();
                    cloned.rank = (out.len() + 1) as i32;
                    out.push(cloned);
                }
            }
        }
        let truncated = total_available > out.len();
        Ok(ImportListFetchResult::new(out, truncated))
    }

    async fn test_connection(&self) -> Result<()> {
        self.config.validate()?;
        let res = self.fetch_authed("/users/settings").await?;
        drop(res);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn simkl_provider_fetches_movies_shows_and_anime_with_bearer_auth() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/all-items/plantowatch"))
            .and(header("authorization", "Bearer simkl-secret-tok"))
            .and(header("simkl-api-key", "simkl-app-cid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "movies": [
                    { "movie": { "title": "Dune", "year": 2021, "ids": { "tmdb": "438631", "imdb": "tt1160419" } } }
                ],
                "shows": [
                    { "show": { "title": "Severance", "year": 2022, "ids": { "tvdb": 371980 } } }
                ],
                "anime": [
                    { "show": { "title": "Frieren", "year": 2023, "ids": { "mal": "52991", "anilist": "154587" } } }
                ]
            })))
            .mount(&server)
            .await;

        let provider = SimklImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            SimklImportConfig::default(),
            Some(SecretString::from("simkl-secret-tok".to_string())),
        )
        .with_client_id(Some(SecretString::from("simkl-app-cid".to_string())))
        .with_base_url(Some(server.uri()))
        .expect("valid base url");

        let res = provider.fetch_items(50).await.expect("fetch simkl items");
        let items = res.items;
        assert!(!res.truncated);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].tmdb_id, Some(438631));
        assert_eq!(items[1].tvdb_id, Some(371980));
        assert_eq!(items[2].media_type, MediaType::Anime);
        assert_eq!(items[2].mal_id, Some(52991));
        assert_eq!(items[2].anilist_id, Some(154587));
    }

    #[test]
    fn simkl_config_deserializes_plan_to_watch_and_watchlist_alias() {
        let canonical: SimklImportConfig =
            serde_json::from_value(json!({ "list_kind": "plan_to_watch" })).expect("canonical");
        assert_eq!(canonical.list_kind, SimklListKind::PlanToWatch);

        let legacy_alias: SimklImportConfig =
            serde_json::from_value(json!({ "list_kind": "watchlist" })).expect("alias");
        assert_eq!(legacy_alias.list_kind, SimklListKind::PlanToWatch);

        let all_kind: SimklImportConfig =
            serde_json::from_value(json!({ "list_kind": "all" })).expect("all");
        assert_eq!(all_kind.list_kind, SimklListKind::All);
    }

    #[tokio::test]
    async fn simkl_handles_null_arrays_anilist_dedup_interleaving_score_and_lightweight_test() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/all-items/plantowatch"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "movies": [
                    { "user_rating": 8, "movie": { "title": "M1", "year": 2020, "ids": { "tmdb": 1 } } },
                    { "user_rating": 7, "movie": { "title": "M2", "year": 2021, "ids": { "tmdb": 2 } } }
                ],
                "shows": null,
                "anime": [
                    { "user_rating": 9, "show": { "title": "A1", "year": 2023, "ids": { "anilist": 100 } } },
                    { "user_rating": 10, "show": { "title": "A2", "year": 2024, "ids": { "anilist": 200 } } }
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "user": { "name": "ok" } })))
            .expect(1)
            .mount(&server)
            .await;

        let provider = SimklImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            SimklImportConfig { limit: 3, ..Default::default() },
            Some(SecretString::from("tok".to_string())),
        )
        .with_base_url(Some(server.uri()))
        .unwrap();

        let res = provider.fetch_items(3).await.expect("fetch simkl");
        assert!(res.truncated, "4 available > cap 3 must flag truncated");
        assert_eq!(res.items.len(), 3);
        assert_eq!(res.items[0].media_type, MediaType::Movie);
        assert_eq!(res.items[0].score, Some(80.0));
        assert_eq!(res.items[1].media_type, MediaType::Anime);
        assert_eq!(res.items[1].anilist_id, Some(100));
        assert_eq!(res.items[1].score, Some(90.0));
        assert_eq!(res.items[2].media_type, MediaType::Movie);
        provider.test_connection().await.expect("test uses /users/settings");
    }
}
