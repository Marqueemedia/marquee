//! AniList GraphQL anime metadata adapter with instance-owned short-TTL caching.
//!
//! Owns `AnimeClient::fetch_anilist_by_id` and `AnimeClient::search_anilist_by_title`, plus the
//! GraphQL queries and wire DTO conversions. Does *not* own Fribb index syncing (`anime::fribb`),
//! TheXEM lookups (`anime::xem`), or episode correlation (`anime::correlate`).
//! Invariants: executes all HTTP requests via `HttpResilience` with redirects disabled; caches
//! ID lookups in the instance-owned `moka::future::Cache` (zero process-global `OnceLock`).

use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::Deserialize;

use crate::http::{DEFAULT_MAX_RESPONSE_BYTES, read_limited_json};
use crate::metadata::{deserialize_null_default, send_idempotent_post_with_resilience};
use crate::resilience::ClassifiedHttpError;

use super::dto::{AniListMediaInfo, AniListNextAiring, AniListRelation};
use super::{ANILIST_TIMEOUT, AnimeClient};

const ANILIST_BY_ID_QUERY: &str = r#"
query ($id: Int) {
  Media(id: $id, type: ANIME) {
    id
    idMal
    format
    status
    episodes
    title {
      romaji
      english
      native
    }
    synonyms
    nextAiringEpisode {
      episode
      airingAt
    }
    relations {
      edges {
        relationType
        node {
          id
          format
          title {
            romaji
            english
          }
        }
      }
    }
  }
}
"#;

const ANILIST_BY_IDS_QUERY: &str = r#"
query ($ids: [Int]) {
  Page(page: 1, perPage: 50) {
    media(id_in: $ids, type: ANIME) {
      id
      idMal
      format
      status
      episodes
      title {
        romaji
        english
        native
      }
      synonyms
      nextAiringEpisode {
        episode
        airingAt
      }
      relations {
        edges {
          relationType
          node {
            id
            format
            title {
              romaji
              english
            }
          }
        }
      }
    }
  }
}
"#;

const ANILIST_SEARCH_QUERY: &str = r#"
query ($search: String) {
  Page(page: 1, perPage: 5) {
    media(search: $search, type: ANIME, sort: POPULARITY_DESC) {
      id
      idMal
      format
      status
      episodes
      title {
        romaji
        english
        native
      }
      synonyms
      nextAiringEpisode {
        episode
        airingAt
      }
      relations {
        edges {
          relationType
          node {
            id
            format
            title {
              romaji
              english
            }
          }
        }
      }
    }
  }
}
"#;

#[derive(Deserialize)]
struct AniListErrorItem {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    status: Option<i32>,
}

#[derive(Deserialize)]
struct AniListSingleResponse {
    data: Option<AniListSingleData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    errors: Vec<AniListErrorItem>,
}

#[derive(Deserialize)]
struct AniListSingleData {
    #[serde(rename = "Media")]
    media: Option<AniListMediaRaw>,
}

#[derive(Deserialize)]
struct AniListPageResponse {
    data: Option<AniListPageData>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    errors: Vec<AniListErrorItem>,
}

#[derive(Deserialize)]
struct AniListPageData {
    #[serde(rename = "Page")]
    page: Option<AniListPageInner>,
}

#[derive(Deserialize)]
struct AniListPageInner {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    media: Vec<Option<AniListMediaRaw>>,
}

#[derive(Deserialize)]
struct AniListMediaRaw {
    id: i32,
    #[serde(rename = "idMal")]
    id_mal: Option<i32>,
    format: Option<String>,
    status: Option<String>,
    episodes: Option<i32>,
    title: Option<AniListTitleRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    synonyms: Vec<Option<String>>,
    #[serde(rename = "nextAiringEpisode")]
    next_airing_episode: Option<AniListNextAiringRaw>,
    relations: Option<AniListRelationsRaw>,
}

#[derive(Deserialize)]
struct AniListTitleRaw {
    romaji: Option<String>,
    english: Option<String>,
    native: Option<String>,
}

#[derive(Deserialize)]
struct AniListNextAiringRaw {
    episode: i32,
    #[serde(rename = "airingAt")]
    airing_at: i64,
}

#[derive(Deserialize)]
struct AniListRelationsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    edges: Vec<Option<AniListRelationEdgeRaw>>,
}

#[derive(Deserialize)]
struct AniListRelationEdgeRaw {
    #[serde(rename = "relationType")]
    relation_type: Option<String>,
    node: Option<AniListRelationNodeRaw>,
}

#[derive(Deserialize)]
struct AniListRelationNodeRaw {
    id: i32,
    format: Option<String>,
    title: Option<AniListTitleRaw>,
}

pub(super) fn non_empty_trimmed_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

impl From<AniListMediaRaw> for AniListMediaInfo {
    fn from(raw: AniListMediaRaw) -> Self {
        let (title_romaji, title_english, title_native) = match raw.title {
            Some(t) => (
                non_empty_trimmed_opt(t.romaji),
                non_empty_trimmed_opt(t.english),
                non_empty_trimmed_opt(t.native),
            ),
            None => (None, None, None),
        };
        let relations = raw
            .relations
            .map(|r| {
                r.edges
                    .into_iter()
                    .flatten()
                    .filter_map(|e| {
                        let node = e.node?;
                        let title = node.title.and_then(|t| {
                            non_empty_trimmed_opt(t.english)
                                .or_else(|| non_empty_trimmed_opt(t.romaji))
                        })?;
                        Some(AniListRelation {
                            relation_type: e.relation_type.unwrap_or_else(|| "OTHER".to_string()),
                            anilist_id: node.id,
                            title,
                            format: node.format,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Self {
            anilist_id: raw.id,
            mal_id: raw.id_mal,
            title_romaji,
            title_english,
            title_native,
            synonyms: raw
                .synonyms
                .into_iter()
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            episodes: raw.episodes,
            format: raw.format,
            status: raw.status,
            next_airing: raw.next_airing_episode.map(|n| AniListNextAiring {
                episode: n.episode,
                airing_at: n.airing_at,
            }),
            relations,
        }
    }
}

fn format_anilist_errors(errors: &[AniListErrorItem]) -> String {
    let parts: Vec<String> = errors
        .iter()
        .filter_map(|e| match (e.status, e.message.as_deref()) {
            (Some(st), Some(msg)) => Some(format!("[{st}] {msg}")),
            (None, Some(msg)) => Some(msg.to_string()),
            (Some(st), None) => Some(format!("HTTP {st}")),
            (None, None) => None,
        })
        .collect();
    if parts.is_empty() {
        "unknown GraphQL error".to_string()
    } else {
        parts.join("; ")
    }
}

impl AnimeClient {
    async fn post_anilist_graphql<T: serde::de::DeserializeOwned>(
        &self,
        body: &serde_json::Value,
        allow_not_found: bool,
        req_context: &str,
        json_context: &str,
    ) -> Result<Option<T>> {
        let client = self.http.get_or_build_no_redirects(false, None).await?;
        let res = send_idempotent_post_with_resilience(&self.resilience, "anilist", || {
            client
                .post(&self.anilist_url)
                .timeout(ANILIST_TIMEOUT)
                .json(body)
        })
        .await
        .with_context(|| req_context.to_string())?;

        if allow_not_found && res.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !res.status().is_success() {
            let status = res.status();
            return Err(ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("AniList returned HTTP {status}"),
            )
            .into());
        }

        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .map(Some)
            .with_context(|| json_context.to_string())
    }

    /// Fetches a single anime entry by AniList ID, returning `Ok(None)` when not found.
    /// Successful results are cached in an instance-owned short-TTL cache to reduce API churn.
    pub async fn fetch_anilist_by_id(&self, anilist_id: i32) -> Result<Option<AniListMediaInfo>> {
        if anilist_id <= 0 {
            return Ok(None);
        }
        if let Some(cached) = self.anilist_by_id_cache.get(&anilist_id).await {
            return Ok(cached);
        }
        let body = serde_json::json!({
            "query": ANILIST_BY_ID_QUERY,
            "variables": { "id": anilist_id },
        });
        let Some(parsed) = self
            .post_anilist_graphql::<AniListSingleResponse>(
                &body,
                true,
                "AniList GraphQL request failed",
                "Invalid AniList JSON",
            )
            .await?
        else {
            self.anilist_by_id_cache.insert(anilist_id, None).await;
            return Ok(None);
        };

        if !parsed.errors.is_empty() {
            let is_not_found = parsed.errors.iter().all(|e| {
                e.status == Some(404)
                    || e.message
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("Not Found."))
                    || e.message
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("Not Found"))
            });
            if is_not_found {
                self.anilist_by_id_cache.insert(anilist_id, None).await;
                return Ok(None);
            }
            let formatted = format_anilist_errors(&parsed.errors);
            if let Some(media) = parsed.data.and_then(|d| d.media) {
                tracing::warn!(
                    errors = %formatted,
                    "AniList returned partial GraphQL errors alongside Media data"
                );
                let info = Some(AniListMediaInfo::from(media));
                self.anilist_by_id_cache
                    .insert(anilist_id, info.clone())
                    .await;
                return Ok(info);
            }
            bail!("AniList GraphQL error: {formatted}");
        }
        let info = parsed
            .data
            .and_then(|d| d.media)
            .map(AniListMediaInfo::from);
        self.anilist_by_id_cache
            .insert(anilist_id, info.clone())
            .await;
        Ok(info)
    }

    /// Batch-fetches multiple anime entries by AniList ID using a single `Page.media(id_in: ...)`
    /// GraphQL query for cache misses (chunks of up to 50 IDs), populating `anilist_by_id_cache`.
    pub async fn fetch_anilist_by_ids(
        &self,
        anilist_ids: &[i32],
    ) -> Result<std::collections::HashMap<i32, AniListMediaInfo>> {
        let mut out = std::collections::HashMap::new();
        let mut missing = Vec::new();
        let mut seen = std::collections::HashSet::new();

        for &id in anilist_ids {
            if id <= 0 || !seen.insert(id) {
                continue;
            }
            if let Some(cached) = self.anilist_by_id_cache.get(&id).await {
                if let Some(info) = cached {
                    out.insert(id, info);
                }
            } else {
                missing.push(id);
            }
        }

        for chunk in missing.chunks(50) {
            let body = serde_json::json!({
                "query": ANILIST_BY_IDS_QUERY,
                "variables": { "ids": chunk },
            });
            let Some(parsed) = self
                .post_anilist_graphql::<AniListPageResponse>(
                    &body,
                    false,
                    "AniList batch GraphQL request failed",
                    "Invalid AniList batch JSON",
                )
                .await?
            else {
                continue;
            };
            if !parsed.errors.is_empty() {
                bail!(
                    "AniList batch GraphQL error: {}",
                    format_anilist_errors(&parsed.errors)
                );
            }
            let mut found = std::collections::HashSet::new();
            for raw in parsed
                .data
                .and_then(|d| d.page)
                .map(|p| p.media)
                .unwrap_or_default()
                .into_iter()
                .flatten()
            {
                let id = raw.id;
                if id <= 0 {
                    continue;
                }
                let info = AniListMediaInfo::from(raw);
                found.insert(id);
                self.anilist_by_id_cache
                    .insert(id, Some(info.clone()))
                    .await;
                out.insert(id, info);
            }
            for &id in chunk {
                if !found.contains(&id) {
                    self.anilist_by_id_cache.insert(id, None).await;
                }
            }
        }

        Ok(out)
    }

    /// Searches AniList for up to 5 anime entries matching `title`, sorted by popularity.
    pub async fn search_anilist_by_title(&self, title: &str) -> Result<Vec<AniListMediaInfo>> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let body = serde_json::json!({
            "query": ANILIST_SEARCH_QUERY,
            "variables": { "search": trimmed },
        });
        let Some(parsed) = self
            .post_anilist_graphql::<AniListPageResponse>(
                &body,
                false,
                "AniList GraphQL search failed",
                "Invalid AniList search JSON",
            )
            .await?
        else {
            return Ok(Vec::new());
        };

        let results: Vec<AniListMediaInfo> = parsed
            .data
            .and_then(|d| d.page)
            .map(|p| {
                p.media
                    .into_iter()
                    .flatten()
                    .map(AniListMediaInfo::from)
                    .collect()
            })
            .unwrap_or_default();

        if !parsed.errors.is_empty() {
            let formatted = format_anilist_errors(&parsed.errors);
            if !results.is_empty() {
                tracing::warn!(
                    errors = %formatted,
                    "AniList search returned partial GraphQL errors alongside Page data"
                );
                return Ok(results);
            }
            bail!("AniList GraphQL search error: {formatted}");
        }

        Ok(results)
    }
}
