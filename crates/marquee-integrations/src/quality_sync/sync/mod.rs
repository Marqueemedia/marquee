//! Hardened TRaSH Guides (JSON) and Profilarr/Dictionarry (YAML) quality sync client facade.
//!
//! Owns `QualitySyncClient` construction and `list_catalog_profiles`, re-exporting DTOs and
//! mappers. Delegates remote bundle assembly to `sync::bundle` and pasted payload parsing to
//! `sync::raw_payload`.
//! Invariants: decoupled from DB persistence; blocks redirects and scopes GitHub tokens to HTTPS GitHub hosts.

mod bundle;
mod dto;
mod fetch;
mod mapper;
mod raw_payload;
#[cfg(test)]
mod tests;

use std::time::Duration;

use anyhow::Result;
use secrecy::{ExposeSecret, SecretString};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

pub use self::dto::{
    CatalogKind, CatalogProfileEntry, ParsedRawPayload, QualitySyncResult, SyncedCustomFormat,
    SyncedQualityProfile,
};
pub(crate) use self::mapper::{ArrCfSpecInput, convert_arr_cf_specs};
pub use self::mapper::{map_arr_numeric_field, map_trash_implementation, slug_from_url, slugify};

use self::dto::SourceListing;
use self::mapper::{is_sonarr_media_type, url_filename_stem};

const SYNC_TIMEOUT: Duration = Duration::from_secs(15);
const FETCH_CONCURRENCY: usize = 8;
const MAX_CUSTOM_FORMAT_URLS: usize = 500;
const MAX_PROFILE_URLS: usize = 200;
const MAX_QUALITY_NESTING_DEPTH: usize = 16;

/// Hardened TRaSH Guides (JSON) & Profilarr/Dictionarry (YAML via `serde-saphyr`) sync client.
/// Completely decoupled from DB persistence, redirect-safe, and token-scoped to HTTPS GitHub hosts only.
#[derive(Clone)]
pub struct QualitySyncClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    github_token: Option<SecretString>,
}

impl std::fmt::Debug for QualitySyncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QualitySyncClient")
            .field("has_github_token", &self.github_token.is_some())
            .finish()
    }
}

impl QualitySyncClient {
    pub fn new(http: HttpClientFactory) -> Self {
        Self {
            http,
            resilience: HttpResilience::new(),
            github_token: None,
        }
    }

    pub fn with_resilience(mut self, resilience: HttpResilience) -> Self {
        self.resilience = resilience;
        self
    }

    pub fn with_github_token(mut self, token: Option<SecretString>) -> Self {
        self.github_token = token.filter(|t| !t.expose_secret().trim().is_empty());
        self
    }

    /// Lists available quality profiles in a remote TRaSH or Profilarr repository.
    pub async fn list_catalog_profiles(
        &self,
        kind: &str,
        repo_url: &str,
        branch: &str,
        media_type: &str,
    ) -> Result<Vec<CatalogProfileEntry>> {
        let catalog_kind = CatalogKind::parse(kind)?;
        let (profiles_dir, extensions): (String, &[&str]) = match catalog_kind {
            CatalogKind::Profilarr => ("profiles".to_string(), &[".yml", ".yaml"]),
            CatalogKind::Trash => {
                let section = if is_sonarr_media_type(media_type) {
                    "sonarr"
                } else {
                    "radarr"
                };
                (
                    format!("docs/json/{section}/quality-profiles"),
                    &[".json"],
                )
            }
        };

        let SourceListing::Files {
            mut profile_urls, ..
        } = self
            .resolve_source_files(repo_url, branch, None, &profiles_dir, extensions, None)
            .await?
        else {
            return Ok(Vec::new());
        };
        profile_urls.truncate(MAX_PROFILE_URLS);

        let mut entries = Vec::with_capacity(profile_urls.len());
        for url in profile_urls {
            let decoded = url_filename_stem(&url);
            let display_name = decoded
                .replace(['-', '_'], " ")
                .split_whitespace()
                .map(|w| {
                    let mut chars = w.chars();
                    match chars.next() {
                        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let slug = slugify(&decoded);
            entries.push(CatalogProfileEntry {
                name: display_name,
                slug,
                download_url: url,
                kind: catalog_kind.as_str().to_string(),
                media_type: media_type.to_string(),
            });
        }
        entries.sort_by_key(|a| a.name.to_ascii_lowercase());
        Ok(entries)
    }
}
