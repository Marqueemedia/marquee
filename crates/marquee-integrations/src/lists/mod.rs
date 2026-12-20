use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{MdbListClient, MdbListTarget, parse_mdblist_target};

/// Provider-agnostic media item returned by any [`ImportListProvider`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub overview: Option<String>,
    pub score: Option<f64>,
}

/// Provider-agnostic summary used by list pickers (e.g. MDBList user/top lists).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalListSummary {
    pub external_id: String,
    pub name: String,
    pub description: Option<String>,
    pub item_count: Option<i32>,
    pub media_type: Option<String>,
    pub is_private: bool,
    pub url: Option<String>,
}

#[async_trait]
pub trait ImportListProvider: Send + Sync {
    fn provider_type(&self) -> ImportListProviderType;
    async fn fetch_items(&self, max_items: usize) -> Result<Vec<ExternalListItem>>;
    async fn test_connection(&self) -> Result<()>;
}

/// Provider-specific configuration stored in `import_lists.config_json` for MDBList.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

impl MdbListImportConfig {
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
                return Ok(MdbListTarget::UserSlug {
                    username: u.to_string(),
                    slug: s.to_string(),
                });
            }
        }
        if let Some(raw) = self.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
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

    async fn fetch_items(&self, max_items: usize) -> Result<Vec<ExternalListItem>> {
        let target = self
            .config
            .resolve_target()
            .context("Invalid MDBList import list target")?;
        let effective_limit = (self.config.limit.clamp(1, 500) as usize).min(max_items.max(1));
        let mut collected = Vec::new();
        let mut offset: u32 = 0;

        while collected.len() < effective_limit {
            let remaining = (effective_limit - collected.len()).min(200) as u32;
            let page = self
                .client
                .fetch_list_items(&target, remaining, offset)
                .await?;
            let page_len = page.len();
            if page_len == 0 {
                break;
            }
            for item in page {
                collected.push(ExternalListItem {
                    rank: item.rank,
                    media_type: item.media_type,
                    tmdb_id: item.tmdb_id,
                    imdb_id: item.imdb_id,
                    tvdb_id: item.tvdb_id,
                    title: item.title,
                    year: item.year,
                    poster_url: item.poster_url,
                    overview: item.overview,
                    score: item.score,
                });
                if collected.len() >= effective_limit {
                    break;
                }
            }
            if (page_len as u32) < remaining {
                break;
            }
            offset = offset.saturating_add(page_len as u32);
        }

        Ok(collected)
    }

    async fn test_connection(&self) -> Result<()> {
        let target = self.config.resolve_target()?;
        let _ = self.client.fetch_list_items(&target, 5, 0).await?;
        Ok(())
    }
}
