//! Pluggable Import List Provider framework (MDBList & Trakt targets; extensible to Letterboxd).
//!
//! Owns the [`ImportListProvider`] trait, declarative [`ImportListCapabilities`] +
//! [`import_list_capabilities`], [`validate_provider_config`], [`build_import_list_provider`]
//! factory, and provider-agnostic list item/summary DTOs.
//! Concrete providers live in dedicated files (`mdblist.rs`, `trakt.rs`).
//! Does *not* own DB persistence, list scheduling, or catalog/request mutations
//! (`marquee-core::import_lists`).

pub mod mdblist;
pub mod trakt;

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use marquee_domain::{ImportListProviderType, MediaType};

use crate::metadata::{MdbListClient, TraktClient};

pub use mdblist::{MdbListImportConfig, MdbListImportListProvider};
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

/// Provider-specific runtime client bundle passed into [`build_import_list_provider`].
pub enum ImportListProviderClient {
    MdbList(MdbListClient),
    Trakt {
        client: TraktClient,
        access_token: Option<SecretString>,
    },
}

/// Validates a provider's raw `config_json` payload without performing any network calls.
pub fn validate_provider_config(
    provider: ImportListProviderType,
    config: &Value,
) -> Result<()> {
    match provider {
        ImportListProviderType::MdbList => {
            let parsed: MdbListImportConfig = serde_json::from_value(config.clone())
                .context("Invalid MDBList config")?;
            parsed
                .resolve_target()
                .context("Invalid MDBList target")?;
            Ok(())
        }
        ImportListProviderType::Trakt => {
            let parsed: TraktImportConfig = serde_json::from_value(config.clone())
                .context("Invalid Trakt config")?;
            parsed.validate().context("Invalid Trakt import list config")?;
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
            let parsed: MdbListImportConfig = serde_json::from_value(config.clone())
                .context("Invalid MDBList config")?;
            parsed.resolve_target()?;
            Ok(Box::new(MdbListImportListProvider::new(mdb_client, parsed)))
        }
        (
            ImportListProviderType::Trakt,
            ImportListProviderClient::Trakt {
                client: trakt_client,
                access_token,
            },
        ) => {
            let parsed: TraktImportConfig = serde_json::from_value(config.clone())
                .context("Invalid Trakt config")?;
            parsed.validate()?;
            Ok(Box::new(TraktImportListProvider::new(
                trakt_client,
                parsed,
                access_token,
            )))
        }
        _ => bail!("Mismatched import list provider type and client bundle"),
    }
}
