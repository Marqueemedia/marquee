//! Prowlarr v1 REST API client for syncing indexers, tags, and capabilities.
//!
//! Owns `ProwlarrClient`, `fetch_snapshot`, and re-exports `types` and `mapping`.
//! Does *not* perform Torznab/Newznab release searches (`indexers/client/mod.rs`), sync download
//! clients (Prowlarr masks client secrets and does not proxy them), or persist synced records
//! (`marquee-core::acquisition::prowlarr`).
//! Invariants: validates `api_key` header safety, enforces a 30s snapshot deadline, uses
//! `redact_secrets_in_text`, skips non-video indexers cleanly, and wraps secrets in `SecretString`.

mod mapping;
mod types;

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::header::HeaderValue;
use secrecy::{ExposeSecret, SecretString};

use marquee_domain::IndexerProtocol;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_secrets_in_text,
    redact_url_secrets, reject_cloud_metadata_url,
};
use crate::resilience::HttpResilience;

use super::IndexerCapabilities;

pub use self::mapping::{indexer_matches_tags, is_prowlarr_proxy_url};
use self::mapping::{field_i32, flatten_caps_categories, validate_http_url_no_creds};
pub use self::types::{
    ProwlarrSnapshot, ProwlarrSystemStatus, ProwlarrTag, SyncedProwlarrIndexer,
};
use self::types::ProwlarrIndexerRaw;

const PROWLARR_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SUPPORTED_PARAMS: usize = 64;

#[derive(Clone)]
pub struct ProwlarrClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_key: SecretString,
    allow_insecure_tls: bool,
}

impl ProwlarrClient {
    pub fn new(
        http: HttpClientFactory,
        base_url: impl Into<String>,
        api_key: SecretString,
        allow_insecure_tls: bool,
    ) -> Result<Self> {
        let raw_base = base_url.into();
        if raw_base.trim().is_empty() {
            bail!("Prowlarr base URL is required");
        }
        let base = validate_http_url_no_creds(&raw_base)?;
        let key_trim = api_key.expose_secret().trim();
        if key_trim.is_empty() {
            bail!("Prowlarr API key is required");
        }
        HeaderValue::from_str(key_trim)
            .map_err(|_| anyhow::anyhow!("Prowlarr API key contains invalid HTTP header bytes"))?;
        Ok(Self {
            http,
            resilience: HttpResilience::new(),
            base_url: base,
            api_key,
            allow_insecure_tls,
        })
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.base_url);
        reject_cloud_metadata_url(&url)?;
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;

        let api_key = self.api_key.expose_secret().trim();
        let res = self
            .resilience
            .send_with_retry("prowlarr", || {
                client
                    .get(&url)
                    .header("X-Api-Key", api_key)
                    .timeout(Duration::from_secs(15))
            })
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Failed to reach Prowlarr at {}: {}",
                    redact_url_secrets(&url),
                    redact_secrets_in_text(&e.to_string())
                )
            })?;

        if !res.status().is_success() {
            bail!("Prowlarr {path} returned HTTP {}", res.status());
        }

        read_limited_json(res, DEFAULT_MAX_RESPONSE_BYTES)
            .await
            .with_context(|| format!("Invalid JSON from Prowlarr {path}"))
    }

    pub async fn test_connection(&self) -> Result<ProwlarrSystemStatus> {
        self.get_json("/api/v1/system/status").await
    }

    pub async fn fetch_tags(&self) -> Result<Vec<ProwlarrTag>> {
        self.get_json("/api/v1/tag").await
    }

    pub async fn fetch_snapshot(&self) -> Result<ProwlarrSnapshot> {
        tokio::time::timeout(PROWLARR_SNAPSHOT_TIMEOUT, self.fetch_snapshot_inner())
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Prowlarr snapshot sync timed out after {}s",
                    PROWLARR_SNAPSHOT_TIMEOUT.as_secs()
                )
            })?
    }

    async fn fetch_snapshot_inner(&self) -> Result<ProwlarrSnapshot> {
        let status = self.test_connection().await?;
        let (tags_res, indexers_res) = tokio::join!(
            self.fetch_tags(),
            self.get_json::<Vec<ProwlarrIndexerRaw>>("/api/v1/indexer"),
        );
        let tags = tags_res?;
        let raw_indexers = indexers_res?;

        let tag_map: HashMap<i64, String> = tags
            .iter()
            .map(|t| (t.id, t.label.trim().to_string()))
            .filter(|(_, l)| !l.is_empty())
            .collect();

        let mut warnings = Vec::new();

        let mut indexers = Vec::with_capacity(raw_indexers.len());
        for raw in raw_indexers {
            if raw.id <= 0 {
                warnings.push(format!(
                    "Skipped Prowlarr indexer '{}' with invalid remote id {}",
                    raw.name, raw.id
                ));
                continue;
            }
            let protocol = match raw.protocol.trim().to_ascii_lowercase().as_str() {
                "usenet" => IndexerProtocol::Newznab,
                "torrent" => IndexerProtocol::Torznab,
                other => {
                    warnings.push(format!(
                        "Skipped Prowlarr indexer '{}' with unsupported protocol '{other}'",
                        raw.name
                    ));
                    continue;
                }
            };

            let mut cats: Vec<i32> = Vec::new();
            let mut advertised_any_cats = false;
            let mut synced_caps: Option<IndexerCapabilities> = None;
            if let Some(ref c) = raw.capabilities {
                advertised_any_cats = !c.categories.is_empty();
                flatten_caps_categories(&c.categories, 0, &mut cats);
                let norm_params = |list: &[String]| -> Vec<String> {
                    let mut out = Vec::new();
                    let mut seen = HashSet::new();
                    for p in list {
                        if out.len() >= MAX_SUPPORTED_PARAMS {
                            break;
                        }
                        let s = p.trim().to_ascii_lowercase();
                        if !s.is_empty() && seen.insert(s.clone()) {
                            out.push(s);
                        }
                    }
                    out
                };
                let search_params = norm_params(&c.search_params);
                let movie_search_params = norm_params(&c.movie_search_params);
                let tv_search_params = norm_params(&c.tv_search_params);
                if !search_params.is_empty()
                    || !movie_search_params.is_empty()
                    || !tv_search_params.is_empty()
                {
                    synced_caps = Some(IndexerCapabilities {
                        server_title: Some(raw.name.clone()),
                        supports_search: !search_params.is_empty(),
                        supports_movies: !movie_search_params.is_empty(),
                        supports_tv: !tv_search_params.is_empty(),
                        supports_anime: cats.iter().any(|id| (5070..=5079).contains(id)),
                        categories: Vec::new(),
                        search_params,
                        movie_search_params,
                        tv_search_params,
                    });
                }
            }
            cats.retain(|id| (2000..3000).contains(id) || (5000..6000).contains(id));
            cats.sort_unstable();
            cats.dedup();
            if cats.is_empty() {
                if advertised_any_cats {
                    warnings.push(format!(
                        "Skipped non-video Prowlarr indexer '{}' (no movie/TV categories advertised)",
                        raw.name
                    ));
                    continue;
                }
                cats = vec![2000, 5000];
            }

            let min_seeders = field_i32(&raw.fields, "minimumSeeders")
                .or_else(|| field_i32(&raw.fields, "torrentBaseSettings.appMinimumSeeders"))
                .unwrap_or(if protocol == IndexerProtocol::Torznab {
                    1
                } else {
                    0
                })
                .max(0);

            let prowlarr_remote_labels: Vec<String> = raw
                .tags
                .iter()
                .filter_map(|id| tag_map.get(id).cloned())
                .collect();

            indexers.push(SyncedProwlarrIndexer {
                remote_id: raw.id,
                name: raw.name,
                enabled: raw.enable,
                protocol,
                proxy_url: format!("{}/{}/api", self.base_url, raw.id),
                categories: cats,
                priority: raw.priority.clamp(1, 50),
                minimum_seeders: min_seeders,
                prowlarr_remote_labels,
                capabilities: synced_caps,
            });
        }

        Ok(ProwlarrSnapshot {
            status,
            tags,
            indexers,
            warnings,
        })
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
