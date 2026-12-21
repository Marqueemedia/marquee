//! Prowlarr v1 REST API client for syncing indexers, tags, capabilities, and download clients.
//!
//! Owns `ProwlarrClient`, `ProwlarrSnapshot`, `SyncedProwlarrIndexer`, `SyncedProwlarrDownloadClient`,
//! and tag/proxy-URL/masked-secret helpers. Does *not* perform Torznab/Newznab release searches
//! (`indexers/client.rs`) or persist synced records (`marquee-core::integrations`).
//! Invariants: wraps synced client credentials in `SecretString` with redacted `Debug` and enforces SSRF URL validation.

use std::collections::HashMap;
use std::net::Ipv6Addr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use marquee_domain::{DownloadClientType, IndexerProtocol};

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, deserialize_null_default, read_limited_json,
    redact_url_secrets, reject_cloud_metadata_url, validate_base_url,
};
use crate::resilience::HttpResilience;

use super::IndexerCapabilities;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProwlarrSystemStatus {
    pub app_name: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProwlarrTag {
    pub id: i64,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProwlarrFieldRaw {
    pub name: String,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProwlarrCapsCategoryRaw {
    pub id: i32,
    #[serde(
        rename = "subCategories",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pub sub_categories: Vec<ProwlarrCapsCategoryRaw>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProwlarrCapsRaw {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub categories: Vec<ProwlarrCapsCategoryRaw>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub search_params: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub movie_search_params: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tv_search_params: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProwlarrIndexerRaw {
    pub id: i64,
    pub name: String,
    #[serde(default = "default_true")]
    pub enable: bool,
    pub protocol: String,
    #[serde(default = "default_priority")]
    pub priority: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub fields: Vec<ProwlarrFieldRaw>,
    #[serde(default)]
    pub capabilities: Option<ProwlarrCapsRaw>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProwlarrDownloadClientRaw {
    pub name: String,
    #[serde(default = "default_true")]
    pub enable: bool,
    pub implementation: String,
    #[serde(default = "default_one")]
    pub priority: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tags: Vec<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub fields: Vec<ProwlarrFieldRaw>,
}

fn default_true() -> bool {
    true
}

fn default_priority() -> i32 {
    25
}

fn default_one() -> i32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncedProwlarrIndexer {
    pub remote_id: i64,
    pub name: String,
    pub enabled: bool,
    pub protocol: IndexerProtocol,
    pub proxy_url: String,
    pub categories: Vec<i32>,
    pub priority: i32,
    pub minimum_seeders: i32,
    /// Prowlarr-internal tag labels preserved separately so `marquee-core` can keep user tags clean.
    pub prowlarr_remote_labels: Vec<String>,
    /// Optional search capabilities extracted from Prowlarr's indexer metadata to pre-warm caps cache.
    #[serde(default)]
    pub capabilities: Option<IndexerCapabilities>,
}

#[derive(Clone)]
pub struct SyncedProwlarrDownloadClient {
    pub name: String,
    pub enabled: bool,
    pub client_type: DownloadClientType,
    pub base_url: String,
    pub username: Option<String>,
    pub secret: Option<SecretString>,
    pub secret_was_masked: bool,
    pub movie_category: String,
    pub tv_category: String,
    pub anime_category: String,
    pub add_paused: bool,
    pub priority: i32,
    pub prowlarr_remote_labels: Vec<String>,
}

impl std::fmt::Debug for SyncedProwlarrDownloadClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncedProwlarrDownloadClient")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .field("client_type", &self.client_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("username", &self.username)
            .field("has_secret", &self.secret.is_some())
            .field("secret_was_masked", &self.secret_was_masked)
            .field("movie_category", &self.movie_category)
            .field("tv_category", &self.tv_category)
            .field("anime_category", &self.anime_category)
            .field("add_paused", &self.add_paused)
            .field("priority", &self.priority)
            .field("prowlarr_remote_labels", &self.prowlarr_remote_labels)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ProwlarrSnapshot {
    pub status: ProwlarrSystemStatus,
    pub tags: Vec<ProwlarrTag>,
    pub indexers: Vec<SyncedProwlarrIndexer>,
    pub download_clients: Vec<SyncedProwlarrDownloadClient>,
    pub warnings: Vec<String>,
}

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
        if api_key.expose_secret().trim().is_empty() {
            bail!("Prowlarr API key is required");
        }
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
            .with_context(|| {
                format!(
                    "Failed to reach Prowlarr at {}",
                    redact_url_secrets(&url)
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
        let status = self.test_connection().await?;
        let (tags_res, indexers_res, clients_res) = tokio::join!(
            self.fetch_tags(),
            self.get_json::<Vec<ProwlarrIndexerRaw>>("/api/v1/indexer"),
            self.get_json::<Vec<ProwlarrDownloadClientRaw>>("/api/v1/downloadclient"),
        );
        let tags = tags_res?;
        let raw_indexers = indexers_res?;

        let tag_map: HashMap<i64, String> = tags
            .iter()
            .map(|t| (t.id, t.label.trim().to_string()))
            .filter(|(_, l)| !l.is_empty())
            .collect();

        let mut warnings = Vec::new();
        let raw_clients = match clients_res {
            Ok(clients) => clients,
            Err(err) => {
                // Decouple `/api/v1/downloadclient` failures from aborting indexer sync.
                warnings.push(format!(
                    "Prowlarr download clients could not be fetched (indexers synced normally): {}",
                    crate::http::redact_urls_in_text(&err.to_string())
                ));
                Vec::new()
            }
        };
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
            let mut synced_caps: Option<IndexerCapabilities> = None;
            if let Some(ref c) = raw.capabilities {
                flatten_caps_categories(&c.categories, 0, &mut cats);
                let norm_params = |list: &[String]| -> Vec<String> {
                    let mut out = Vec::new();
                    for p in list {
                        let s = p.trim().to_ascii_lowercase();
                        if !s.is_empty() && !out.contains(&s) {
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
                cats = vec![2000, 5000];
            }

            let min_seeders = field_i32(&raw.fields, "minimumSeeders")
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

        let mut download_clients = Vec::with_capacity(raw_clients.len());
        for raw in raw_clients {
            let Some(client_type) = map_prowlarr_download_client(&raw.implementation) else {
                warnings.push(format!(
                    "Skipped Prowlarr download client '{}' ({})",
                    raw.name, raw.implementation
                ));
                continue;
            };
            let base_url = match build_client_url_internal(client_type, &raw.fields) {
                Ok(u) => u,
                Err(err) => {
                    warnings.push(format!(
                        "Skipped Prowlarr download client '{}': {err}",
                        raw.name
                    ));
                    continue;
                }
            };
            let username = field_str(&raw.fields, "username");
            let raw_secret = field_str(&raw.fields, "apiKey")
                .or_else(|| field_str(&raw.fields, "password"));
            let (secret, secret_was_masked) = match raw_secret {
                Some(s) if is_masked_secret(&s) => {
                    warnings.push(format!(
                        "Prowlarr masked credential for download client '{}'; update secret manually if needed",
                        raw.name
                    ));
                    (None, true)
                }
                Some(s) => (Some(SecretString::new(s.into_boxed_str())), false),
                None => (None, false),
            };

            let fallback_cat = field_str(&raw.fields, "category");
            let movie_category = field_str(&raw.fields, "movieCategory")
                .or_else(|| fallback_cat.clone())
                .unwrap_or_else(|| "marquee-movies".to_string());
            let tv_category = field_str(&raw.fields, "tvCategory")
                .or_else(|| fallback_cat.clone())
                .unwrap_or_else(|| "marquee-tv".to_string());
            let anime_category = field_str(&raw.fields, "animeCategory")
                .or(fallback_cat)
                .unwrap_or_else(|| "marquee-anime".to_string());
            let add_paused = field_bool(&raw.fields, "addPaused").unwrap_or(false);
            let prowlarr_remote_labels: Vec<String> = raw
                .tags
                .iter()
                .filter_map(|id| tag_map.get(id).cloned())
                .collect();

            download_clients.push(SyncedProwlarrDownloadClient {
                name: raw.name,
                enabled: raw.enable,
                client_type,
                base_url,
                username,
                secret,
                secret_was_masked,
                movie_category,
                tv_category,
                anime_category,
                add_paused,
                priority: raw.priority.clamp(1, 50),
                prowlarr_remote_labels,
            });
        }

        Ok(ProwlarrSnapshot {
            status,
            tags,
            indexers,
            download_clients,
            warnings,
        })
    }
}

fn field_str(fields: &[ProwlarrFieldRaw], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn field_i32(fields: &[ProwlarrFieldRaw], name: &str) -> Option<i32> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(|v| {
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
        })
}

fn field_bool(fields: &[ProwlarrFieldRaw], name: &str) -> Option<bool> {
    fields
        .iter()
        .find(|f| f.name.eq_ignore_ascii_case(name))
        .and_then(|f| f.value.as_ref())
        .and_then(|v| {
            v.as_bool()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<bool>().ok()))
        })
}

fn map_prowlarr_download_client(implementation: &str) -> Option<DownloadClientType> {
    match implementation.trim().to_ascii_lowercase().as_str() {
        "qbittorrent" => Some(DownloadClientType::Qbittorrent),
        "transmission" => Some(DownloadClientType::Transmission),
        "deluge" => Some(DownloadClientType::Deluge),
        "rtorrent" | "rutorent" => Some(DownloadClientType::Rtorrent),
        "torrentblackhole" => Some(DownloadClientType::TorrentBlackhole),
        "sabnzbd" => Some(DownloadClientType::Sabnzbd),
        "nzbget" => Some(DownloadClientType::Nzbget),
        "usenetblackhole" => Some(DownloadClientType::UsenetBlackhole),
        _ => None,
    }
}

/// Detect placeholder masked secrets like `"********"` returned by Prowlarr APIs.
pub fn is_masked_secret(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty() && trimmed.chars().all(|c| c == '*')
}

/// Format a Prowlarr download-client field set into a Marquee `base_url` / blackhole watch folder.
pub fn build_client_url(
    client_type: DownloadClientType,
    fields_json: &[serde_json::Value],
) -> Result<String> {
    let raw_fields: Vec<ProwlarrFieldRaw> = fields_json
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    build_client_url_internal(client_type, &raw_fields)
}

fn build_client_url_internal(
    client_type: DownloadClientType,
    fields: &[ProwlarrFieldRaw],
) -> Result<String> {
    if matches!(
        client_type,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole
    ) {
        let folder = match client_type {
            DownloadClientType::TorrentBlackhole => field_str(fields, "torrentFolder"),
            DownloadClientType::UsenetBlackhole => field_str(fields, "nzbFolder"),
            _ => None,
        }
        .or_else(|| field_str(fields, "watchFolder"))
        .context("Blackhole client missing folder path")?;
        if folder.chars().any(char::is_control)
            || folder.split(['/', '\\']).any(|seg| seg == "..")
        {
            bail!("Blackhole folder path contains disallowed control characters or '..'");
        }
        return Ok(folder);
    }

    let host = field_str(fields, "host").context("Download client missing host")?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower.starts_with("http://") || host_lower.starts_with("https://") {
        return validate_http_url_no_creds(&host);
    }

    if host.contains('@')
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#' | '\\'))
    {
        bail!("Download client host contains disallowed characters");
    }

    let use_ssl = field_bool(fields, "useSsl").unwrap_or(false);
    let scheme = if use_ssl { "https" } else { "http" };
    let default_port = match client_type {
        DownloadClientType::Qbittorrent
        | DownloadClientType::Sabnzbd
        | DownloadClientType::Rtorrent => 8080,
        DownloadClientType::Transmission => 9091,
        DownloadClientType::Deluge => 8112,
        DownloadClientType::Nzbget => 6789,
        DownloadClientType::TorrentBlackhole | DownloadClientType::UsenetBlackhole => 0,
    };
    let port = match field_i32(fields, "port") {
        Some(p) if (1..=65535).contains(&p) => p,
        Some(p) => bail!("Download client port {p} is out of valid range (1..=65535)"),
        None => default_port,
    };

    let url_base = field_str(fields, "urlBase").or_else(|| {
        (client_type == DownloadClientType::Rtorrent).then(|| "RPC2".to_string())
    });
    let suffix = url_base
        .as_deref()
        .map(|s| s.trim().trim_matches('/'))
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{s}"))
        .unwrap_or_default();

    let authority = if let Ok(v6) = host.parse::<Ipv6Addr>() {
        format!("[{v6}]:{port}")
    } else if let Some(rest) = host.strip_prefix('[') {
        if let Some(inner) = rest.strip_suffix(']') {
            let v6 = inner
                .parse::<Ipv6Addr>()
                .context("Invalid bracketed IPv6 host")?;
            format!("[{v6}]:{port}")
        } else if let Some((inner, port_str)) = rest.split_once("]:") {
            let v6 = inner
                .parse::<Ipv6Addr>()
                .context("Invalid bracketed IPv6 host")?;
            let inline_port: u16 = port_str
                .parse()
                .ok()
                .filter(|&p| p >= 1)
                .context("Invalid port on bracketed IPv6 host")?;
            format!("[{v6}]:{inline_port}")
        } else {
            bail!("Invalid bracketed IPv6 download client host");
        }
    } else if let Some((h, port_str)) = host.split_once(':') {
        if h.is_empty() || port_str.contains(':') {
            bail!("Invalid host:port format on download client");
        }
        let inline_port: u16 = port_str
            .parse()
            .ok()
            .filter(|&p| p >= 1)
            .context("Invalid inline port on download client host")?;
        format!("{h}:{inline_port}")
    } else {
        format!("{host}:{port}")
    };

    let built = format!("{scheme}://{authority}{suffix}");
    validate_http_url_no_creds(&built)
}

fn validate_http_url_no_creds(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        bail!("URL contains disallowed control characters");
    }
    let clean = validate_base_url(trimmed, trimmed)?;
    let parsed = url::Url::parse(&clean).context("Invalid URL")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        bail!("URL must not contain embedded username or password credentials");
    }
    Ok(clean)
}

fn flatten_caps_categories(cats: &[ProwlarrCapsCategoryRaw], depth: usize, out: &mut Vec<i32>) {
    if depth >= 8 {
        return;
    }
    for cat in cats {
        out.push(cat.id);
        if !cat.sub_categories.is_empty() {
            flatten_caps_categories(&cat.sub_categories, depth + 1, out);
        }
    }
}

/// Returns true if `indexer_url` matches Prowlarr's `{prowlarr_base}/{digits}/api` proxy form.
pub fn is_prowlarr_proxy_url(indexer_url: &str, prowlarr_base: &str) -> bool {
    let base = prowlarr_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    let url = indexer_url.trim().trim_end_matches('/');
    let Some(prefix_stripped) = url
        .get(..base.len())
        .filter(|head| head.eq_ignore_ascii_case(base))
        .map(|_| &url[base.len()..])
    else {
        return false;
    };
    let Some(rest) = prefix_stripped.strip_prefix('/') else {
        return false;
    };
    let Some((digits, tail)) = rest.split_once('/') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && tail.eq_ignore_ascii_case("api")
}

/// Tag routing check that ignores the `"prowlarr"` provenance tag so all indexers stay usable unless
/// explicit media-routing tags were configured. Untagged media does NOT match tag-restricted indexers.
pub fn indexer_matches_tags(item_tags: &[i64], indexer_tags: &[(i64, &str)]) -> bool {
    let routing: Vec<i64> = indexer_tags
        .iter()
        .filter(|(_, label)| !label.trim().eq_ignore_ascii_case("prowlarr"))
        .map(|(id, _)| *id)
        .collect();
    if routing.is_empty() {
        return true;
    }
    routing.iter().any(|id| item_tags.contains(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_embedded_creds_and_blackhole_traversal() {
        let http = HttpClientFactory::new_default();
        assert!(
            ProwlarrClient::new(
                http,
                "http://user:pass@127.0.0.1:9696",
                SecretString::from("key".to_string()),
                false,
            )
            .is_err()
        );
        assert!(
            build_client_url(
                DownloadClientType::Qbittorrent,
                &[serde_json::json!({ "name": "host", "value": "http://u:p@127.0.0.1:8080" })]
            )
            .is_err()
        );
        assert!(
            build_client_url(
                DownloadClientType::TorrentBlackhole,
                &[serde_json::json!({ "name": "torrentFolder", "value": "/downloads/../etc" })]
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn fetch_snapshot_returns_indexers_with_warning_when_downloadclient_endpoint_fails() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/system/status"))
            .and(header("X-Api-Key", "p-key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "appName": "Prowlarr", "version": "1.30" })),
            )
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/tag"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/indexer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "id": 7,
                    "name": "ExampleTracker",
                    "enable": true,
                    "protocol": "torrent",
                    "priority": 10,
                    "tags": [],
                    "fields": []
                }
            ])))
            .mount(&srv)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/downloadclient"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&srv)
            .await;

        let client = ProwlarrClient::new(
            HttpClientFactory::new_default(),
            srv.uri(),
            SecretString::from("p-key".to_string()),
            false,
        )
        .unwrap();
        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.indexers.len(), 1);
        assert_eq!(snap.indexers[0].name, "ExampleTracker");
        assert!(snap.download_clients.is_empty());
        assert!(
            snap.warnings
                .iter()
                .any(|w| w.contains("download clients could not be fetched")),
            "expected warning for downloadclient failure: {:?}",
            snap.warnings
        );
    }
}
