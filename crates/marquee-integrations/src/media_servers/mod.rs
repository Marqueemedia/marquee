pub mod client;
pub mod plex_discovery;
pub mod plex_watchlist;

use anyhow::Result;
use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use marquee_domain::MediaServerType;

use crate::http::HttpClientFactory;

pub use plex_discovery::PlexDiscoveryStore;
pub use plex_watchlist::{
    DEFAULT_PLEX_DISCOVER_BASE_URL, PlexWatchlistClient, PlexWatchlistEntry, PlexWatchlistError,
    PlexWatchlistFetchResult, PlexWatchlistGuids, parse_plex_guid_strings,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MediaServerEvent {
    Import,
    Upgrade,
    Rename,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct PathMapping {
    pub local_prefix: String,
    pub remote_prefix: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct RemoteLibraryInfo {
    pub id: String,
    pub name: String,
    pub media_type: String,
    pub locations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, ToSchema)]
pub struct MediaServerTestResult {
    pub server_name: String,
    pub server_version: String,
    pub libraries: Vec<RemoteLibraryInfo>,
}

#[async_trait]
pub trait MediaServerClient: Send + Sync {
    async fn test(&self) -> Result<MediaServerTestResult>;
    async fn refresh_path(&self, path: &str, event: MediaServerEvent) -> Result<String>;
    async fn refresh_all(&self) -> Result<String>;
}

#[derive(Clone)]
pub struct HttpMediaServerClient {
    pub http: HttpClientFactory,
    pub server_type: MediaServerType,
    pub base_url: String,
    pub api_token: SecretString,
    pub allow_insecure_tls: bool,
    pub path_mappings: Vec<PathMapping>,
}

impl std::fmt::Debug for HttpMediaServerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpMediaServerClient")
            .field("server_type", &self.server_type)
            .field("base_url", &crate::http::redact_url_secrets(&self.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("path_mappings", &self.path_mappings)
            .finish()
    }
}

#[async_trait]
impl MediaServerClient for HttpMediaServerClient {
    async fn test(&self) -> Result<MediaServerTestResult> {
        client::test_connection(
            &self.http,
            self.server_type,
            &self.base_url,
            self.api_token.expose_secret(),
            self.allow_insecure_tls,
        )
        .await
    }

    async fn refresh_path(&self, path: &str, event: MediaServerEvent) -> Result<String> {
        let mapped = apply_path_mappings(path, &self.path_mappings);
        client::refresh_library(
            &self.http,
            self.server_type,
            &self.base_url,
            self.api_token.expose_secret(),
            self.allow_insecure_tls,
            Some(mapped.as_str()),
            event,
        )
        .await
    }

    async fn refresh_all(&self) -> Result<String> {
        client::refresh_library(
            &self.http,
            self.server_type,
            &self.base_url,
            self.api_token.expose_secret(),
            self.allow_insecure_tls,
            None,
            MediaServerEvent::Import,
        )
        .await
    }
}

/// Translate a local Marquee filesystem path to the media server's remote mount path
/// using longest-prefix matching.
pub fn apply_path_mappings(local_path: &str, mappings: &[PathMapping]) -> String {
    let normalized = local_path.replace('\\', "/");
    let mut best: Option<(&PathMapping, usize, usize)> = None;

    for mapping in mappings {
        let lp = mapping.local_prefix.trim().replace('\\', "/");
        if lp.is_empty() {
            continue;
        }
        let (matched, score_len, strip_len) = if lp == "/" {
            (normalized.starts_with('/'), 1usize, 0usize)
        } else {
            let lp_trimmed = lp.trim_end_matches('/');
            if lp_trimmed.is_empty() {
                (false, 0, 0)
            } else {
                let is_match =
                    normalized == lp_trimmed || normalized.starts_with(&format!("{lp_trimmed}/"));
                (is_match, lp_trimmed.len(), lp_trimmed.len())
            }
        };
        if matched && best.is_none_or(|(_, len, _)| score_len > len) {
            best = Some((mapping, score_len, strip_len));
        }
    }

    if let Some((mapping, _, strip_len)) = best {
        let raw_rp = mapping.remote_prefix.trim();
        let use_backslash = raw_rp.contains('\\');
        let rp = raw_rp
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        let rest = &normalized[strip_len..];
        let joined = if rp.is_empty() && rest.is_empty() {
            "/".to_string()
        } else if rest.is_empty() || rest.starts_with('/') {
            format!("{rp}{rest}")
        } else {
            format!("{rp}/{rest}")
        };
        if use_backslash {
            joined.replace('/', "\\")
        } else {
            joined
        }
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_prefix_path_mapping_wins() {
        let mappings = vec![
            PathMapping {
                local_prefix: "/data".to_string(),
                remote_prefix: "/media".to_string(),
            },
            PathMapping {
                local_prefix: "/data/movies/4k".to_string(),
                remote_prefix: "/mnt/uhd".to_string(),
            },
        ];

        assert_eq!(
            apply_path_mappings("/data/movies/4k/Dune/Dune.mkv", &mappings),
            "/mnt/uhd/Dune/Dune.mkv"
        );
        assert_eq!(
            apply_path_mappings("/data/tv/Breaking Bad/ep.mkv", &mappings),
            "/media/tv/Breaking Bad/ep.mkv"
        );
        assert_eq!(
            apply_path_mappings("/other/path/file.mkv", &mappings),
            "/other/path/file.mkv"
        );
        assert_eq!(
            apply_path_mappings(
                "/data",
                &[PathMapping {
                    local_prefix: "/data".to_string(),
                    remote_prefix: "/".to_string(),
                }]
            ),
            "/"
        );
    }
}
