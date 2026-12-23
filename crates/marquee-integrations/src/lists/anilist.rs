//! AniList GraphQL OAuth import list provider adapter (`graphql.anilist.co`).
//!
//! Owns [`AniListImportConfig`], [`AniListWatchStatus`], and [`AniListImportListProvider`]
//! implementing [`ImportListProvider`].
//! Does *not* own OAuth callback/poll (`lists::relay_oauth`) or local `anime_id_mappings`
//! lookup (`marquee-core::import_lists::sync`).
//! Invariants: queries `Viewer` + `MediaListCollection(type: ANIME)` via `Authorization: Bearer`,
//! maps `MOVIE` format to `MediaType::Movie` and all other anime formats to `MediaType::Anime`,
//! populates `anilist_id` and `mal_id` for zero-API local resolution via `anime_id_mappings`.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_bytes, redact_secrets_in_text,
    validate_base_url,
};
use crate::metadata::send_with_resilience;
use crate::resilience::HttpResilience;

use super::{ExternalListItem, ImportListProvider};

pub const DEFAULT_ANILIST_GRAPHQL_URL: &str = "https://graphql.anilist.co";
const ANILIST_TIMEOUT: Duration = Duration::from_secs(20);

const VIEWER_QUERY: &str = "query { Viewer { id name } }";
const COLLECTION_QUERY: &str = r#"
query ($userId: Int!, $statusIn: [MediaListStatus]) {
  MediaListCollection(userId: $userId, type: ANIME, status_in: $statusIn) {
    lists {
      entries {
        media {
          id
          idMal
          format
          seasonYear
          averageScore
          title { english romaji }
          coverImage { large }
        }
      }
    }
  }
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum AniListWatchStatus {
    #[default]
    Planning,
    Current,
    Completed,
    Paused,
    Dropped,
    Repeating,
    All,
}

impl AniListWatchStatus {
    fn graphql_statuses(self) -> Option<Vec<&'static str>> {
        match self {
            Self::Planning => Some(vec!["PLANNING"]),
            Self::Current => Some(vec!["CURRENT"]),
            Self::Completed => Some(vec!["COMPLETED"]),
            Self::Paused => Some(vec!["PAUSED"]),
            Self::Dropped => Some(vec!["DROPPED"]),
            Self::Repeating => Some(vec!["REPEATING"]),
            Self::All => None,
        }
    }
}

/// Provider-specific configuration stored in `import_lists.config_json` for AniList.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AniListImportConfig {
    #[serde(default)]
    pub status: AniListWatchStatus,
    #[serde(default = "default_anilist_limit")]
    pub limit: u32,
}

fn default_anilist_limit() -> u32 {
    200
}

impl Default for AniListImportConfig {
    fn default() -> Self {
        Self {
            status: AniListWatchStatus::Planning,
            limit: default_anilist_limit(),
        }
    }
}

impl AniListImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("AniList import list limit must be at least 1");
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct RawViewerEnvelope {
    data: Option<RawViewerData>,
}

#[derive(Debug, Deserialize)]
struct RawViewerData {
    #[serde(rename = "Viewer")]
    viewer: Option<RawViewer>,
}

#[derive(Debug, Deserialize)]
struct RawViewer {
    id: i32,
}

#[derive(Debug, Deserialize)]
struct RawCollectionEnvelope {
    data: Option<RawCollectionData>,
}

#[derive(Debug, Deserialize)]
struct RawCollectionData {
    #[serde(rename = "MediaListCollection")]
    collection: Option<RawMediaListCollection>,
}

#[derive(Debug, Deserialize)]
struct RawMediaListCollection {
    #[serde(default)]
    lists: Vec<RawMediaListGroup>,
}

#[derive(Debug, Deserialize)]
struct RawMediaListGroup {
    #[serde(default)]
    entries: Vec<RawMediaListEntry>,
}

#[derive(Debug, Deserialize)]
struct RawMediaListEntry {
    media: Option<RawAniListMedia>,
}

#[derive(Debug, Deserialize)]
struct RawAniListMedia {
    id: i32,
    #[serde(rename = "idMal")]
    id_mal: Option<i32>,
    format: Option<String>,
    #[serde(rename = "seasonYear")]
    season_year: Option<i32>,
    #[serde(rename = "averageScore")]
    average_score: Option<i32>,
    title: Option<RawAniListTitle>,
    #[serde(rename = "coverImage")]
    cover_image: Option<RawAniListCover>,
}

#[derive(Debug, Deserialize)]
struct RawAniListTitle {
    english: Option<String>,
    romaji: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawAniListCover {
    large: Option<String>,
}

/// [`ImportListProvider`] fetching an authenticated user's AniList anime collection.
pub struct AniListImportListProvider {
    http: HttpClientFactory,
    resilience: HttpResilience,
    config: AniListImportConfig,
    access_token: Option<SecretString>,
    graphql_url: String,
}

impl AniListImportListProvider {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        config: AniListImportConfig,
        access_token: Option<SecretString>,
    ) -> Self {
        Self {
            http,
            resilience,
            config,
            access_token,
            graphql_url: DEFAULT_ANILIST_GRAPHQL_URL.to_string(),
        }
    }

    pub fn with_base_url(mut self, base_url: Option<String>) -> Self {
        if let Some(raw) = base_url.filter(|s| !s.trim().is_empty())
            && let Ok(valid) = validate_base_url(&raw, DEFAULT_ANILIST_GRAPHQL_URL)
        {
            self.graphql_url = valid;
        }
        self
    }

    fn require_token(&self) -> Result<&str> {
        self.access_token
            .as_ref()
            .map(|s| s.expose_secret().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                anyhow::anyhow!("AniList account is not connected (click Sign in with AniList)")
            })
    }

    async fn post_graphql<T: serde::de::DeserializeOwned>(
        &self,
        body: &serde_json::Value,
    ) -> Result<T> {
        let token = self.require_token()?.to_string();
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let url = self.graphql_url.clone();
        let res = send_with_resilience(&self.resilience, "anilist", || {
            client
                .post(&url)
                .header(reqwest::header::ACCEPT, "application/json")
                .bearer_auth(&token)
                .json(body)
                .timeout(ANILIST_TIMEOUT)
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "AniList GraphQL request failed: {}",
                redact_secrets_in_text(&e.to_string())
            )
        })?;

        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            bail!(
                "AniList rejected the OAuth token (HTTP {}) — please reconnect AniList",
                status.as_u16()
            );
        }
        if !status.is_success() {
            bail!("AniList returned HTTP {}", status.as_u16());
        }
        let bytes = read_limited_bytes(res, DEFAULT_MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice(&bytes).context("Failed parsing AniList GraphQL response")
    }

    async fn fetch_viewer_id(&self) -> Result<i32> {
        let payload = serde_json::json!({ "query": VIEWER_QUERY });
        let env: RawViewerEnvelope = self.post_graphql(&payload).await?;
        env.data
            .and_then(|d| d.viewer)
            .map(|v| v.id)
            .filter(|&id| id > 0)
            .context("AniList Viewer query did not return an authenticated user ID")
    }
}

#[async_trait]
impl ImportListProvider for AniListImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::AniList
    }

    async fn fetch_items(&self, max_items: usize) -> Result<Vec<ExternalListItem>> {
        self.config.validate()?;
        let cap = max_items.min(self.config.limit.clamp(1, 500) as usize);
        if cap == 0 {
            return Ok(Vec::new());
        }
        let user_id = self.fetch_viewer_id().await?;
        let variables = match self.config.status.graphql_statuses() {
            Some(statuses) => serde_json::json!({ "userId": user_id, "statusIn": statuses }),
            None => serde_json::json!({ "userId": user_id }),
        };
        let payload = serde_json::json!({
            "query": COLLECTION_QUERY,
            "variables": variables,
        });
        let env: RawCollectionEnvelope = self.post_graphql(&payload).await?;
        let lists = env
            .data
            .and_then(|d| d.collection)
            .map(|c| c.lists)
            .unwrap_or_default();

        let mut out = Vec::new();
        let mut seen = HashSet::<i32>::new();
        for group in lists {
            for entry in group.entries {
                if out.len() >= cap {
                    break;
                }
                let Some(m) = entry.media else { continue };
                if m.id <= 0 || !seen.insert(m.id) {
                    continue;
                }
                let title = m
                    .title
                    .and_then(|t| {
                        t.english
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| t.romaji.filter(|s| !s.trim().is_empty()))
                    })
                    .unwrap_or_else(|| format!("AniList #{0}", m.id));
                let media_type = if m
                    .format
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case("MOVIE"))
                {
                    MediaType::Movie
                } else {
                    MediaType::Anime
                };
                let poster_url = m
                    .cover_image
                    .and_then(|c| c.large)
                    .filter(|u| u.starts_with("https://"));
                let score = m
                    .average_score
                    .filter(|&s| s > 0)
                    .map(|s| (s as f64) / 10.0);
                out.push(ExternalListItem {
                    rank: (out.len() + 1) as i32,
                    media_type,
                    tmdb_id: None,
                    imdb_id: None,
                    tvdb_id: None,
                    anilist_id: Some(m.id),
                    mal_id: m.id_mal.filter(|&v| v > 0),
                    title,
                    year: m.season_year,
                    poster_url,
                    overview: None,
                    score,
                });
            }
        }
        Ok(out)
    }

    async fn test_connection(&self) -> Result<()> {
        self.config.validate()?;
        let _ = self.fetch_viewer_id().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn anilist_provider_resolves_viewer_and_fetches_planning_anime() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("authorization", "Bearer anilist-secret"))
            .and(body_string_contains("Viewer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": { "Viewer": { "id": 99, "name": "otaku" } }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(header("authorization", "Bearer anilist-secret"))
            .and(body_string_contains("MediaListCollection"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "MediaListCollection": {
                        "lists": [{
                            "entries": [
                                {
                                    "media": {
                                        "id": 154587,
                                        "idMal": 52991,
                                        "format": "TV",
                                        "seasonYear": 2023,
                                        "averageScore": 91,
                                        "title": { "english": "Frieren: Beyond Journey's End", "romaji": "Sousou no Frieren" },
                                        "coverImage": { "large": "https://s4.anilist.co/file/anilistcdn/frieren.jpg" }
                                    }
                                },
                                {
                                    "media": {
                                        "id": 21519,
                                        "idMal": 32281,
                                        "format": "MOVIE",
                                        "seasonYear": 2016,
                                        "averageScore": 86,
                                        "title": { "english": "Your Name.", "romaji": "Kimi no Na wa." },
                                        "coverImage": { "large": "http://insecure.example/nope.jpg" }
                                    }
                                }
                            ]
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        let provider = AniListImportListProvider::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            AniListImportConfig::default(),
            Some(SecretString::from("anilist-secret".to_string())),
        )
        .with_base_url(Some(server.uri()));

        let items = provider.fetch_items(50).await.expect("fetch anilist");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].media_type, MediaType::Anime);
        assert_eq!(items[0].anilist_id, Some(154587));
        assert_eq!(items[0].mal_id, Some(52991));
        assert_eq!(items[0].score, Some(9.1));
        assert_eq!(items[1].media_type, MediaType::Movie);
        assert_eq!(items[1].poster_url, None, "http:// poster URLs must be dropped");
    }
}
