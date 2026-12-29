//! MDBList import list provider adapter.
//!
//! Owns [`MdbListImportConfig`] and [`MdbListImportListProvider`] over [`MdbListClient`].
//! Does *not* own DB persistence or catalog mutations (`marquee-core::import_lists`).
//! Invariants: validates `username`+`slug` against path traversal, advances `offset` by upstream
//! `raw_count`, deduplicates across pages, and reports `truncated` when capped.

use std::collections::HashSet;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{MdbListClient, MdbListTarget, parse_mdblist_target};

use super::{ExternalListItem, ImportListFetchResult, ImportListProvider};

/// Provider-specific configuration stored in `import_lists.config_json` for MDBList.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MdbListImportConfig {
    /// Numeric MDBList list ID (optional if `url` or `username`+`slug` is set).
    #[serde(default)]
    pub list_id: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    /// Optional pasted URL or `username/slug` string.
    #[serde(default)]
    pub url: Option<String>,
    /// Maximum items to pull from MDBList per sync (defaults to 200, capped at 500).
    #[serde(default = "default_mdblist_fetch_limit")]
    pub limit: u32,
}

fn default_mdblist_fetch_limit() -> u32 {
    200
}

impl Default for MdbListImportConfig {
    fn default() -> Self {
        Self {
            list_id: None,
            username: None,
            slug: None,
            url: None,
            limit: default_mdblist_fetch_limit(),
        }
    }
}

impl MdbListImportConfig {
    pub fn validate(&self) -> Result<()> {
        if self.limit == 0 {
            bail!("MDBList import list limit must be at least 1");
        }
        let _ = self.resolve_target()?;
        Ok(())
    }

    pub fn resolve_target(&self) -> Result<MdbListTarget> {
        if let Some(id) = self.list_id
            && id > 0
        {
            return Ok(MdbListTarget::ListId(id));
        }
        if let (Some(u), Some(s)) = (self.username.as_deref(), self.slug.as_deref()) {
            let u = u.trim();
            let s = s.trim();
            if !u.is_empty() && !s.is_empty() {
                if u.contains('/')
                    || u.contains('\\')
                    || u.contains("..")
                    || u.chars().any(|c| c.is_control() || c.is_whitespace())
                    || s.contains('/')
                    || s.contains('\\')
                    || s.contains("..")
                    || s.chars().any(|c| c.is_control() || c.is_whitespace())
                {
                    bail!("MDBList username and slug must be single safe path segments");
                }
                return parse_mdblist_target(&format!("{u}/{s}"));
            }
        }
        if let Some(raw) = self
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return parse_mdblist_target(raw);
        }
        bail!("MDBList config requires list_id, username+slug, or url");
    }
}

pub struct MdbListImportListProvider {
    client: MdbListClient,
    config: MdbListImportConfig,
}

impl MdbListImportListProvider {
    pub fn new(client: MdbListClient, config: MdbListImportConfig) -> Self {
        Self { client, config }
    }
}

#[async_trait]
impl ImportListProvider for MdbListImportListProvider {
    fn provider_type(&self) -> ImportListProviderType {
        ImportListProviderType::MdbList
    }

    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult> {
        const MAX_PAGES: usize = 10;

        let target = self
            .config
            .resolve_target()
            .context("Invalid MDBList import list target")?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        let mut collected = Vec::new();
        let mut seen: HashSet<(MediaType, Option<i32>, Option<i32>, String, String, Option<i32>)> =
            HashSet::new();
        let mut offset: u32 = 0;
        let mut truncated = false;

        for page_idx in 0..MAX_PAGES {
            if collected.len() >= effective_limit {
                break;
            }
            let page_size = (effective_limit - collected.len()).clamp(50, 200) as u32;
            let page = self
                .client
                .fetch_list_items(&target, page_size, offset)
                .await?;
            if page.raw_count == 0 {
                break;
            }
            let mut hit_limit_with_more = false;
            for item in page.items {
                let dedup = (
                    item.media_type,
                    item.tmdb_id,
                    item.tvdb_id,
                    item.imdb_id.clone().unwrap_or_default().to_ascii_lowercase(),
                    item.title.trim().to_ascii_lowercase(),
                    item.year,
                );
                if !seen.insert(dedup) {
                    continue;
                }
                if collected.len() >= effective_limit {
                    hit_limit_with_more = true;
                    break;
                }
                collected.push(ExternalListItem {
                    rank: item.rank,
                    media_type: item.media_type,
                    tmdb_id: item.tmdb_id,
                    imdb_id: item.imdb_id,
                    tvdb_id: item.tvdb_id,
                    anilist_id: None,
                    mal_id: None,
                    title: item.title,
                    year: item.year,
                    poster_url: item.poster_url,
                    overview: item.overview,
                    score: item.score,
                });
            }
            offset = offset.saturating_add(page.raw_count as u32);
            let page_maybe_full = (page.raw_count as u32) >= page_size;
            if hit_limit_with_more {
                truncated = true;
                break;
            }
            if !page_maybe_full {
                break;
            }
            if collected.len() >= effective_limit || page_idx + 1 >= MAX_PAGES {
                truncated = true;
                break;
            }
        }

        Ok(ImportListFetchResult::new(collected, truncated))
    }

    async fn test_connection(&self) -> Result<()> {
        let target = self.config.resolve_target()?;
        let _ = self.client.fetch_list_items(&target, 5, 0).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use secrecy::SecretString;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use crate::http::HttpClientFactory;

    use super::*;

    #[tokio::test]
    async fn mdblist_import_provider_advances_offset_by_raw_count_when_items_are_filtered() {
        let srv = MockServer::start().await;

        let mut page1: Vec<serde_json::Value> = (0..49)
            .map(|i| {
                serde_json::json!({
                    "rank": i + 1,
                    "title": format!("Unsupported {i}"),
                    "mediatype": "podcast"
                })
            })
            .collect();
        page1.push(serde_json::json!({
            "rank": 50,
            "id": 603,
            "imdb_id": "tt0133093",
            "title": "The Matrix",
            "release_year": 1999,
            "mediatype": "movie"
        }));
        Mock::given(method("GET"))
            .and(path("/lists/77/items"))
            .and(query_param("unified", "1"))
            .and(query_param("offset", "0"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page1))
            .mount(&srv)
            .await;

        Mock::given(method("GET"))
            .and(path("/lists/77/items"))
            .and(query_param("unified", "1"))
            .and(query_param("offset", "50"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "rank": 51,
                    "id": 550,
                    "imdb_id": "tt0137523",
                    "title": "Fight Club",
                    "release_year": 1999,
                    "mediatype": "movie"
                }
            ])))
            .mount(&srv)
            .await;

        let client = MdbListClient::new(
            HttpClientFactory::new_default(),
            srv.uri(),
            SecretString::from("test-key".to_string()),
        )
        .unwrap();
        let provider = MdbListImportListProvider::new(
            client,
            MdbListImportConfig {
                list_id: Some(77),
                limit: 10,
                ..Default::default()
            },
        );
        let items = provider.fetch_items(10).await.unwrap().items;
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].tmdb_id, Some(603));
        assert_eq!(items[1].tmdb_id, Some(550));
    }

    #[test]
    fn mdblist_config_rejects_path_traversal_in_username_or_slug() {
        let bad = MdbListImportConfig {
            username: Some("..".to_string()),
            slug: Some("admin".to_string()),
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad_slug = MdbListImportConfig {
            username: Some("alice".to_string()),
            slug: Some("../secret".to_string()),
            ..Default::default()
        };
        assert!(bad_slug.validate().is_err());
    }
}
