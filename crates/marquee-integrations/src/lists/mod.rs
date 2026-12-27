//! Pluggable Import List Provider framework (MDBList, Trakt, TMDB, Plex, Letterboxd, Simkl,
//! AniList, MyAnimeList, Custom JSON/RSS) and Relay OAuth Broker client.
//!
//! Owns [`ImportListProvider`], [`ImportListCapabilities`], [`validate_provider_config`],
//! [`build_import_list_provider`], and [`RelayOAuthClient`]. Concrete providers live in dedicated
//! modules sharing `http_fetch.rs`, `rss_parser/`, and `relay_oauth/`.
//! Does *not* own DB persistence, list scheduling, or catalog mutations (`marquee-core::import_lists`).

pub mod anilist;
pub mod custom_json;
pub mod custom_rss;
pub mod http_fetch;
pub mod letterboxd;
pub mod mdblist;
pub mod myanimelist;
pub mod plex;
pub mod relay_oauth;
pub mod rss_parser;
pub mod simkl;
pub mod tmdb;
pub mod trakt;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::http::HttpClientFactory;
use crate::metadata::{MdbListClient, TmdbClient, TmdbV4UserClient, TraktClient};
use crate::resilience::HttpResilience;

pub use anilist::{
    AniListImportConfig, AniListImportListProvider, AniListWatchStatus, DEFAULT_ANILIST_GRAPHQL_URL,
};
pub use custom_json::{CustomJsonImportConfig, CustomJsonImportListProvider};
pub use custom_rss::{CustomRssImportConfig, CustomRssImportListProvider};
pub use http_fetch::{
    MAX_IMPORT_LIST_RESPONSE_BYTES, validate_custom_auth_header_name,
    validate_custom_auth_header_value, validate_feed_url,
};
pub use letterboxd::{
    LetterboxdImportConfig, LetterboxdImportListProvider, parse_letterboxd_username,
};
pub use mdblist::{MdbListImportConfig, MdbListImportListProvider};
pub use myanimelist::{
    DEFAULT_MAL_BASE_URL, MalApiUnauthorizedError, MalWatchStatus, MyAnimeListImportConfig,
    MyAnimeListImportListProvider,
};
pub use plex::{PlexImportConfig, PlexImportListProvider, PlexImportMode, validate_plex_rss_url};
pub use relay_oauth::{
    RelayCallbackStart, RelayMdbListDeviceStart, RelayOAuthClient, RelayOAuthPollResult,
    RelayOAuthProviders, RelayOAuthToken, RelaySimklPinStart, RelaySimklPollResult,
    RelayTmdbPollResult, RelayTmdbStart, RelayTraktPkcePollResult,
};
pub use rss_parser::{RssParseOptions, RssParseResult, parse_feed_xml};
pub use simkl::{
    DEFAULT_SIMKL_BASE_URL, SimklImportConfig, SimklImportListProvider, SimklListKind,
    SimklMediaScope,
};
pub use tmdb::{
    TmdbImportConfig, TmdbImportListKind, TmdbImportListProvider, TmdbMediaScope, TmdbPersonRole,
    parse_tmdb_numeric_target,
};
pub use trakt::{
    TraktImportConfig, TraktImportListKind, TraktImportListProvider, TraktMediaScope,
};

/// Declarative per-provider capabilities mirroring `downloads::ClientCapabilities`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportListCapabilities {
    pub supports_browse_picker: bool,
    pub supports_secret_override: bool,
    pub max_items_per_sync: u32,
}

/// Returns the static declarative capabilities for an [`ImportListProviderType`].
pub const fn import_list_capabilities(
    provider: ImportListProviderType,
) -> ImportListCapabilities {
    match provider {
        ImportListProviderType::MdbList => ImportListCapabilities {
            supports_browse_picker: true,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::Trakt => ImportListCapabilities {
            supports_browse_picker: true,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::Tmdb => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::Plex => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::Letterboxd => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: false,
            max_items_per_sync: 500,
        },
        ImportListProviderType::CustomJson => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::CustomRss => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
        ImportListProviderType::Simkl
        | ImportListProviderType::AniList
        | ImportListProviderType::MyAnimeList => ImportListCapabilities {
            supports_browse_picker: false,
            supports_secret_override: true,
            max_items_per_sync: 500,
        },
    }
}

/// Provider-agnostic media item returned by any [`ImportListProvider`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalListItem {
    pub rank: i32,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
    #[serde(default)]
    pub anilist_id: Option<i32>,
    #[serde(default)]
    pub mal_id: Option<i32>,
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

/// Result of fetching items from an [`ImportListProvider`].
///
/// When `truncated` is `true`, additional upstream entries existed beyond the returned slice
/// (or a provider page/entry/byte cap was reached), so callers must skip destructive pruning.
#[derive(Debug, Clone)]
pub struct ImportListFetchResult {
    pub items: Vec<ExternalListItem>,
    pub truncated: bool,
}

impl ImportListFetchResult {
    pub fn complete(items: Vec<ExternalListItem>) -> Self {
        Self {
            items,
            truncated: false,
        }
    }

    pub fn new(items: Vec<ExternalListItem>, truncated: bool) -> Self {
        Self { items, truncated }
    }
}

#[async_trait]
pub trait ImportListProvider: Send + Sync {
    fn provider_type(&self) -> ImportListProviderType;
    async fn fetch_items(&self, max_items: usize) -> Result<ImportListFetchResult>;
    async fn test_connection(&self) -> Result<()>;
}

/// Provider-specific runtime client bundle passed into [`build_import_list_provider`].
pub enum ImportListProviderClient {
    MdbList(MdbListClient),
    Trakt {
        client: TraktClient,
        access_token: Option<SecretString>,
    },
    Tmdb {
        client: Box<TmdbClient>,
        v4_client: Option<Box<TmdbV4UserClient>>,
    },
    Plex {
        http: HttpClientFactory,
        resilience: HttpResilience,
        client_identifier: String,
        secret: Option<SecretString>,
        discover_base_url: Option<String>,
    },
    Letterboxd {
        http: HttpClientFactory,
        resilience: HttpResilience,
    },
    CustomJson {
        http: HttpClientFactory,
        resilience: HttpResilience,
        auth_header_value: Option<SecretString>,
    },
    CustomRss {
        http: HttpClientFactory,
        resilience: HttpResilience,
        auth_header_value: Option<SecretString>,
    },
    Simkl {
        http: HttpClientFactory,
        resilience: HttpResilience,
        access_token: Option<SecretString>,
        client_id: Option<SecretString>,
        base_url: Option<String>,
    },
    AniList {
        http: HttpClientFactory,
        resilience: HttpResilience,
        access_token: Option<SecretString>,
        base_url: Option<String>,
    },
    MyAnimeList {
        http: HttpClientFactory,
        resilience: HttpResilience,
        access_token: Option<SecretString>,
        base_url: Option<String>,
    },
}

fn reject_plaintext_secret_keys_in_config(config: &Value, label: &str) -> Result<()> {
    if let Some(obj) = config.as_object() {
        for forbidden in [
            "auth_header_value",
            "secret",
            "secret_override",
            "token",
            "plex_token",
            "api_key",
            "apikey",
            "authorization",
            "password",
        ] {
            if obj.contains_key(forbidden) {
                bail!(
                    "{label} credentials must be provided via secret_override, not inside config_json ('{forbidden}')"
                );
            }
        }
    }
    Ok(())
}

/// Validates a provider's raw `config_json` payload without performing any network calls.
pub fn validate_provider_config(
    provider: ImportListProviderType,
    config: &Value,
) -> Result<()> {
    reject_plaintext_secret_keys_in_config(config, provider.as_str())?;
    match provider {
        ImportListProviderType::MdbList => {
            let parsed: MdbListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid MDBList config")?;
            parsed.validate().context("Invalid MDBList import list config")?;
            Ok(())
        }
        ImportListProviderType::Trakt => {
            let parsed: TraktImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Trakt config")?;
            parsed.validate().context("Invalid Trakt import list config")?;
            Ok(())
        }
        ImportListProviderType::Tmdb => {
            let parsed: TmdbImportConfig =
                serde_json::from_value(config.clone()).context("Invalid TMDB config")?;
            parsed.validate().context("Invalid TMDB import list config")?;
            Ok(())
        }
        ImportListProviderType::Plex => {
            if let Some(obj) = config.as_object() {
                for forbidden in ["rss_url", "url"] {
                    if obj.contains_key(forbidden) {
                        bail!(
                            "Plex credentials and RSS URLs must be provided via secret_override, not inside config_json ('{forbidden}')"
                        );
                    }
                }
            }
            let parsed: PlexImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Plex config")?;
            parsed.validate().context("Invalid Plex import list config")?;
            Ok(())
        }
        ImportListProviderType::Letterboxd => {
            let parsed: LetterboxdImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Letterboxd config")?;
            parsed
                .validate()
                .context("Invalid Letterboxd import list config")?;
            Ok(())
        }
        ImportListProviderType::CustomJson => {
            let parsed: CustomJsonImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Custom JSON config")?;
            parsed
                .validate()
                .context("Invalid Custom JSON import list config")?;
            Ok(())
        }
        ImportListProviderType::CustomRss => {
            let parsed: CustomRssImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Custom RSS config")?;
            parsed
                .validate()
                .context("Invalid Custom RSS import list config")?;
            Ok(())
        }
        ImportListProviderType::Simkl => {
            let parsed: SimklImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Simkl config")?;
            parsed
                .validate()
                .context("Invalid Simkl import list config")?;
            Ok(())
        }
        ImportListProviderType::AniList => {
            let parsed: AniListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid AniList config")?;
            parsed
                .validate()
                .context("Invalid AniList import list config")?;
            Ok(())
        }
        ImportListProviderType::MyAnimeList => {
            let parsed: MyAnimeListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid MyAnimeList config")?;
            parsed
                .validate()
                .context("Invalid MyAnimeList import list config")?;
            Ok(())
        }
    }
}

/// Single factory instantiating the target [`ImportListProvider`] for `provider`.
pub fn build_import_list_provider(
    provider: ImportListProviderType,
    config: &Value,
    client: ImportListProviderClient,
) -> Result<Box<dyn ImportListProvider>> {
    match (provider, client) {
        (ImportListProviderType::MdbList, ImportListProviderClient::MdbList(mdb_client)) => {
            let parsed: MdbListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid MDBList config")?;
            parsed.validate()?;
            Ok(Box::new(MdbListImportListProvider::new(mdb_client, parsed)))
        }
        (
            ImportListProviderType::Trakt,
            ImportListProviderClient::Trakt {
                client: trakt_client,
                access_token,
            },
        ) => {
            let parsed: TraktImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Trakt config")?;
            parsed.validate()?;
            Ok(Box::new(TraktImportListProvider::new(
                trakt_client,
                parsed,
                access_token,
            )))
        }
        (
            ImportListProviderType::Tmdb,
            ImportListProviderClient::Tmdb {
                client: tmdb_client,
                v4_client,
            },
        ) => {
            let parsed: TmdbImportConfig =
                serde_json::from_value(config.clone()).context("Invalid TMDB config")?;
            parsed.validate()?;
            Ok(Box::new(
                TmdbImportListProvider::new(*tmdb_client, parsed)
                    .with_v4_client(v4_client.map(|c| *c)),
            ))
        }
        (
            ImportListProviderType::Plex,
            ImportListProviderClient::Plex {
                http,
                resilience,
                client_identifier,
                secret,
                discover_base_url,
            },
        ) => {
            validate_provider_config(ImportListProviderType::Plex, config)?;
            let parsed: PlexImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Plex config")?;
            Ok(Box::new(
                PlexImportListProvider::new(http, resilience, parsed, secret, client_identifier)
                    .with_discover_base_url(discover_base_url),
            ))
        }
        (
            ImportListProviderType::Letterboxd,
            ImportListProviderClient::Letterboxd { http, resilience },
        ) => {
            let parsed: LetterboxdImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Letterboxd config")?;
            parsed.validate()?;
            Ok(Box::new(LetterboxdImportListProvider::new(
                http, resilience, parsed,
            )))
        }
        (
            ImportListProviderType::CustomJson,
            ImportListProviderClient::CustomJson {
                http,
                resilience,
                auth_header_value,
            },
        ) => {
            let parsed: CustomJsonImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Custom JSON config")?;
            parsed.validate()?;
            Ok(Box::new(CustomJsonImportListProvider::new(
                http,
                resilience,
                parsed,
                auth_header_value,
            )))
        }
        (
            ImportListProviderType::CustomRss,
            ImportListProviderClient::CustomRss {
                http,
                resilience,
                auth_header_value,
            },
        ) => {
            let parsed: CustomRssImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Custom RSS config")?;
            parsed.validate()?;
            Ok(Box::new(CustomRssImportListProvider::new(
                http,
                resilience,
                parsed,
                auth_header_value,
            )))
        }
        (
            ImportListProviderType::Simkl,
            ImportListProviderClient::Simkl {
                http,
                resilience,
                access_token,
                client_id,
                base_url,
            },
        ) => {
            let parsed: SimklImportConfig =
                serde_json::from_value(config.clone()).context("Invalid Simkl config")?;
            parsed.validate()?;
            Ok(Box::new(
                SimklImportListProvider::new(http, resilience, parsed, access_token)
                    .with_client_id(client_id)
                    .with_base_url(base_url)?,
            ))
        }
        (
            ImportListProviderType::AniList,
            ImportListProviderClient::AniList {
                http,
                resilience,
                access_token,
                base_url,
            },
        ) => {
            let parsed: AniListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid AniList config")?;
            parsed.validate()?;
            Ok(Box::new(
                AniListImportListProvider::new(http, resilience, parsed, access_token)
                    .with_base_url(base_url)?,
            ))
        }
        (
            ImportListProviderType::MyAnimeList,
            ImportListProviderClient::MyAnimeList {
                http,
                resilience,
                access_token,
                base_url,
            },
        ) => {
            let parsed: MyAnimeListImportConfig =
                serde_json::from_value(config.clone()).context("Invalid MyAnimeList config")?;
            parsed.validate()?;
            Ok(Box::new(
                MyAnimeListImportListProvider::new(http, resilience, parsed, access_token)
                    .with_base_url(base_url)?,
            ))
        }
        _ => bail!("Mismatched import list provider type and client bundle"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validate_provider_config_rejects_zero_limit_across_all_providers() {
        let cases = [
            (
                ImportListProviderType::MdbList,
                json!({ "list_id": 10, "limit": 0 }),
            ),
            (
                ImportListProviderType::Trakt,
                json!({ "list_kind": "chart", "chart": "trending", "limit": 0 }),
            ),
            (
                ImportListProviderType::Tmdb,
                json!({ "list_kind": "popular", "limit": 0 }),
            ),
            (
                ImportListProviderType::Plex,
                json!({ "mode": "token", "limit": 0 }),
            ),
            (
                ImportListProviderType::Letterboxd,
                json!({ "username": "alice", "limit": 0 }),
            ),
            (
                ImportListProviderType::CustomJson,
                json!({ "url": "https://feeds.example/list.json", "limit": 0 }),
            ),
            (
                ImportListProviderType::CustomRss,
                json!({ "url": "https://feeds.example/list.xml", "limit": 0 }),
            ),
            (ImportListProviderType::Simkl, json!({ "limit": 0 })),
            (ImportListProviderType::AniList, json!({ "limit": 0 })),
            (ImportListProviderType::MyAnimeList, json!({ "limit": 0 })),
        ];
        for (provider, cfg) in cases {
            assert!(
                validate_provider_config(provider, &cfg).is_err(),
                "expected limit=0 rejection for provider {provider:?}"
            );
        }
        assert_eq!(
            crate::http::redact_urls_in_text("connect failed: http://[::1]"),
            "connect failed: http://[::1]/"
        );
    }
}
