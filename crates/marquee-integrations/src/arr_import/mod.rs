//! Read-only, SSRF-safe live API client for Sonarr (v3/v4) and Radarr (v3/v4/v5) migration.
//!
//! Owns `ArrImportClient`, `test_and_detect`, `inspect`, and `fetch_core_snapshot`, re-exporting
//! `dto` and `mapping`. Does *not* persist migrated rows (`marquee-core::arr_migration`) or
//! proxy searches (`indexers/prowlarr`).
//! Invariants: blocks redirects and cloud-metadata SSRF hosts, enforces bounded response reads,
//! never logs or stores the source `X-Api-Key`, and honors `CancellationToken` during Sonarr sync.

mod dto;
mod mapping;
mod phase2_mapping;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures::stream::{self, StreamExt};
use reqwest::header::HeaderValue;
use secrecy::{ExposeSecret, SecretString};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::http::{
    DEFAULT_MAX_RESPONSE_BYTES, HttpClientFactory, read_limited_json, redact_secrets_in_text,
    redact_url_secrets, reject_cloud_metadata_url, validate_base_url,
};
use crate::resilience::HttpResilience;

pub use self::dto::{
    ArrBlocklistPage, ArrBlocklistRecord, ArrCfSpecification, ArrCollection, ArrConnectionSummary,
    ArrCoreSnapshot, ArrCustomFormat, ArrDelayProfile, ArrDownloadClient, ArrEpisode,
    ArrEpisodeFile, ArrFetchOptions, ArrFieldEntry, ArrFileQuality, ArrHistoryPage,
    ArrHistoryRecord, ArrHistoryWindow, ArrImportExclusion, ArrImportList, ArrIndexer,
    ArrIndexerFlags, ArrInspectSnapshot, ArrLanguageRef, ArrMediaInfo, ArrMediaManagementConfig,
    ArrMovie, ArrMovieCollectionRef, ArrMovieFile, ArrNamingConfig, ArrNotification,
    ArrPhase2Snapshot, ArrPreferredTerm, ArrProfileFormatScoreItem, ArrQualityDefinition,
    ArrQualityProfile, ArrQualityProfileItem, ArrQualityRef, ArrQualityRevision, ArrReleaseProfile,
    ArrRemotePathMapping, ArrRootFolder, ArrSeason, ArrSeries, ArrSeriesStats, ArrSourceKind,
    ArrSpecFields, ArrSystemStatus, ArrTag, decode_indexer_flags_bitmask,
};
pub use self::mapping::{
    MappedArrCustomFormat, MappedArrDelayProfile, MappedArrMediaFile, MappedArrNamingOverlay,
    MappedArrQualityProfile, MappedArrReleaseProfile, count_prowlarr_managed_indexers,
    map_arr_custom_format, map_arr_delay_profile, map_arr_media_file_fields,
    map_arr_naming_and_management, map_arr_quality_profile, map_arr_release_profile,
    normalize_arr_minimum_availability, remap_arr_folder_path, validate_arr_naming_template,
    validate_arr_relative_path,
};
pub use self::phase2_mapping::{
    MappedArrConnectionOutcome, MappedArrDownloadClient, MappedArrHistoryEvent,
    MappedArrImportList, MappedArrIndexer, MappedArrIndexerOutcome, MappedArrMediaServer,
    MappedArrNotification, is_arr_masked_secret, is_media_server_implementation,
    is_prowlarr_managed_fields, map_arr_connection, map_arr_download_client,
    map_arr_history_record, map_arr_import_list, map_arr_indexer,
};

/// Typed error returned when the connected `*arr` server kind differs from the requested kind.
#[derive(Debug, Clone, thiserror::Error)]
#[error("Connected to {}, but expected {}", detected.display_name(), expected.display_name())]
pub struct SourceKindMismatchError {
    pub detected: ArrSourceKind,
    pub expected: ArrSourceKind,
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const BULK_MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const BLOCKLIST_PAGE_SIZE: u32 = 250;
const MAX_BLOCKLIST_PAGES: u32 = 40;
const HISTORY_PAGE_SIZE: u32 = 250;
const MAX_HISTORY_PAGES: u32 = 40;
const SERIES_FETCH_CONCURRENCY: usize = 4;

#[derive(Clone)]
pub struct ArrImportClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_key: SecretString,
    allow_insecure_tls: bool,
}

impl std::fmt::Debug for ArrImportClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrImportClient")
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

impl ArrImportClient {
    /// Builds a read-only `*arr` client validating URL scheme, credentials, SSRF metadata guards,
    /// and HTTP header safety for `api_key`.
    pub fn new(
        http: HttpClientFactory,
        base_url: impl Into<String>,
        api_key: SecretString,
        allow_insecure_tls: bool,
    ) -> Result<Self> {
        let raw_base = base_url.into();
        if raw_base.trim().is_empty() {
            bail!("Source server base URL is required");
        }
        let base = validate_base_url(&raw_base, "")?;
        let parsed = Url::parse(&base).context("Invalid source server base URL")?;
        if !matches!(parsed.scheme(), "http" | "https") {
            bail!("Source server URL must use http:// or https://");
        }
        let key_trim = api_key.expose_secret().trim();
        if key_trim.is_empty() {
            bail!("Source server API key is required");
        }
        HeaderValue::from_str(key_trim)
            .map_err(|_| anyhow::anyhow!("Source server API key contains invalid HTTP header bytes"))?;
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

    fn redact_error(&self, raw: &str) -> String {
        let secret = self.api_key.expose_secret().trim();
        let scrubbed = if !secret.is_empty() {
            raw.replace(secret, "[REDACTED]")
        } else {
            raw.to_string()
        };
        redact_secrets_in_text(&scrubbed)
    }

    async fn get_json_limited<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<T> {
        self.get_json_limited_cancellable(path, max_bytes, timeout, None)
            .await
    }

    async fn get_json_limited_cancellable<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        max_bytes: usize,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<T> {
        if let Some(tok) = cancel
            && tok.is_cancelled()
        {
            bail!("Arr migration cancelled");
        }
        let url = format!("{}{path}", self.base_url);
        reject_cloud_metadata_url(&url)?;
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;
        let api_key = self.api_key.expose_secret().trim();
        let req_fut = self.resilience.send_with_retry("arr_import", || {
            client
                .get(&url)
                .header("X-Api-Key", api_key)
                .timeout(timeout)
        });
        let res = match cancel {
            Some(tok) => tokio::select! {
                biased;
                () = tok.cancelled() => bail!("Arr migration cancelled"),
                out = req_fut => out,
            },
            None => req_fut.await,
        }
        .map_err(|e| {
            anyhow::anyhow!(
                "Failed to reach source server at {}: {}",
                redact_url_secrets(&url),
                self.redact_error(&e.to_string())
            )
        })?;

        let status = res.status();
        if status.is_redirection() {
            bail!(
                "Source server {path} returned redirect HTTP {status}; redirects are blocked for security"
            );
        }
        if !status.is_success() {
            bail!("Source server {path} returned HTTP {status}");
        }
        let read_fut = read_limited_json(res, max_bytes);
        match cancel {
            Some(tok) => tokio::select! {
                biased;
                () = tok.cancelled() => bail!("Arr migration cancelled"),
                out = read_fut => out,
            },
            None => read_fut.await,
        }
        .map_err(|e| {
            anyhow::anyhow!(
                "Invalid JSON from {path}: {}",
                self.redact_error(&e.to_string())
            )
        })
    }

    async fn get_json_optional<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        warnings: &mut Vec<String>,
    ) -> Option<T> {
        self.get_json_optional_cancellable(path, warnings, None)
            .await
    }

    async fn get_json_optional_cancellable<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        warnings: &mut Vec<String>,
        cancel: Option<&CancellationToken>,
    ) -> Option<T> {
        if let Some(tok) = cancel
            && tok.is_cancelled()
        {
            return None;
        }
        match self
            .get_json_limited_cancellable::<T>(path, DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, cancel)
            .await
        {
            Ok(val) => Some(val),
            Err(err) => {
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return None;
                }
                warnings.push(format!(
                    "Optional endpoint {path} unavailable: {}",
                    self.redact_error(&err.to_string())
                ));
                None
            }
        }
    }

    /// Queries `/api/v3/system/status` and identifies Radarr vs. Sonarr.
    pub async fn test_and_detect(&self) -> Result<(ArrSourceKind, ArrSystemStatus)> {
        let status: ArrSystemStatus = self
            .get_json_limited("/api/v3/system/status", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
            .await?;
        let kind = ArrSourceKind::from_app_name(&status.app_name).ok_or_else(|| {
            anyhow::anyhow!(
                "Unsupported source app '{}'; expected Radarr or Sonarr",
                self.redact_error(&status.app_name)
            )
        })?;
        Ok((kind, status))
    }

    fn resolve_expected_kind(
        detected: ArrSourceKind,
        expected: Option<ArrSourceKind>,
    ) -> Result<ArrSourceKind> {
        if let Some(exp) = expected
            && exp != detected
        {
            return Err(SourceKindMismatchError {
                detected,
                expected: exp,
            }
            .into());
        }
        Ok(detected)
    }

    /// Collects inventory metadata, counts, and compatibility warnings without fetching
    /// per-series episode trees.
    pub async fn inspect(&self, expected_kind: Option<ArrSourceKind>) -> Result<ArrInspectSnapshot> {
        let (detected, status) = self.test_and_detect().await?;
        let source_kind = Self::resolve_expected_kind(detected, expected_kind)?;
        let mut warnings = Vec::new();

        let root_folders: Vec<ArrRootFolder> = self
            .get_json_limited("/api/v3/rootfolder", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
            .await?;
        let tags: Vec<ArrTag> = self
            .get_json_limited("/api/v3/tag", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
            .await?;
        let quality_definitions: Vec<ArrQualityDefinition> = self
            .get_json_optional("/api/v3/qualitydefinition", &mut warnings)
            .await
            .unwrap_or_default();
        let custom_formats: Vec<ArrCustomFormat> = self
            .get_json_optional("/api/v3/customformat", &mut warnings)
            .await
            .unwrap_or_default();
        let quality_profiles: Vec<ArrQualityProfile> = self
            .get_json_limited("/api/v3/qualityprofile", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
            .await?;
        let delay_profiles: Vec<ArrDelayProfile> = self
            .get_json_optional("/api/v3/delayprofile", &mut warnings)
            .await
            .unwrap_or_default();
        let release_profiles: Vec<ArrReleaseProfile> = if source_kind.is_sonarr() {
            self.get_json_optional("/api/v3/releaseprofile", &mut warnings)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let remote_path_mappings: Vec<ArrRemotePathMapping> = self
            .get_json_optional("/api/v3/remotepathmapping", &mut warnings)
            .await
            .unwrap_or_default();
        let naming_config: Option<ArrNamingConfig> = self
            .get_json_optional("/api/v3/config/naming", &mut warnings)
            .await;
        let media_management_config: Option<ArrMediaManagementConfig> = self
            .get_json_optional("/api/v3/config/mediamanagement", &mut warnings)
            .await;

        let (movies_count, movie_files_count, series_count, episode_files_count, collections_count, exclusions_count) =
            if source_kind.is_sonarr() {
                let series: Vec<ArrSeries> = self
                    .get_json_limited("/api/v3/series", BULK_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
                    .await?;
                let ep_files: u64 = series
                    .iter()
                    .map(|s| s.statistics.as_ref().map(|st| st.episode_file_count).unwrap_or(0))
                    .sum();
                let exclusions: Vec<ArrImportExclusion> = self
                    .get_json_optional("/api/v3/importlistexclusion", &mut warnings)
                    .await
                    .unwrap_or_default();
                (0, 0, series.len() as u64, ep_files, 0, exclusions.len() as u64)
            } else {
                let movies: Vec<ArrMovie> = self
                    .get_json_limited("/api/v3/movie", BULK_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT)
                    .await?;
                let movie_files = movies.iter().filter(|m| m.has_file || m.movie_file.is_some()).count() as u64;
                let collections: Vec<ArrCollection> = self
                    .get_json_optional("/api/v3/collection", &mut warnings)
                    .await
                    .unwrap_or_default();
                let exclusions: Vec<ArrImportExclusion> = self
                    .get_json_optional("/api/v3/exclusions", &mut warnings)
                    .await
                    .unwrap_or_default();
                (
                    movies.len() as u64,
                    movie_files,
                    0,
                    0,
                    collections.len() as u64,
                    exclusions.len() as u64,
                )
            };

        let blocklist_total = self
            .get_json_optional::<ArrBlocklistPage>("/api/v3/blocklist?page=1&pageSize=1", &mut warnings)
            .await
            .map(|p| p.total_records)
            .unwrap_or(0);

        // Phase-2 full snapshots (non-fatal if absent on older versions; no history fetched on inspect).
        let download_clients: Vec<ArrDownloadClient> = self
            .get_json_optional("/api/v3/downloadclient", &mut warnings)
            .await
            .unwrap_or_default();
        let indexers: Vec<ArrIndexer> = self
            .get_json_optional("/api/v3/indexer", &mut warnings)
            .await
            .unwrap_or_default();
        let notifications: Vec<ArrNotification> = self
            .get_json_optional("/api/v3/notification", &mut warnings)
            .await
            .unwrap_or_default();
        let import_lists: Vec<ArrImportList> = self
            .get_json_optional("/api/v3/importlist", &mut warnings)
            .await
            .unwrap_or_default();
        let prowlarr_indexers_count = indexers
            .iter()
            .filter(|i| {
                i.name.to_ascii_lowercase().contains("(prowlarr)")
                    || is_prowlarr_managed_fields(&i.fields)
            })
            .count() as u64;
        let media_servers_count = notifications
            .iter()
            .filter(|n| is_media_server_implementation(&n.implementation))
            .count() as u64;
        let notifications_count = (notifications.len() as u64).saturating_sub(media_servers_count);
        let download_clients_count = download_clients.len() as u64;
        let indexers_count = indexers.len() as u64;
        let import_lists_count = import_lists.len() as u64;

        Ok(ArrInspectSnapshot {
            source_kind,
            status,
            root_folders,
            tags,
            quality_definitions,
            custom_formats,
            quality_profiles,
            delay_profiles,
            release_profiles,
            remote_path_mappings,
            naming_config,
            media_management_config,
            movies_count,
            movie_files_count,
            series_count,
            episode_files_count,
            collections_count,
            exclusions_count,
            blocklist_total,
            download_clients_count,
            indexers_count,
            prowlarr_indexers_count,
            media_servers_count,
            notifications_count,
            import_lists_count,
            phase2: ArrPhase2Snapshot {
                download_clients,
                indexers,
                notifications,
                import_lists,
                history: Vec::new(),
            },
            warnings,
        })
    }

    async fn fetch_blocklist_paginated(
        &self,
        cancel: &CancellationToken,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<ArrBlocklistRecord>> {
        let mut all = Vec::new();
        for page in 1..=MAX_BLOCKLIST_PAGES {
            if cancel.is_cancelled() {
                bail!("Arr migration cancelled while fetching blocklist");
            }
            let path = format!("/api/v3/blocklist?page={page}&pageSize={BLOCKLIST_PAGE_SIZE}");
            let Some(resp) = self
                .get_json_optional_cancellable::<ArrBlocklistPage>(&path, warnings, Some(cancel))
                .await
            else {
                if cancel.is_cancelled() {
                    bail!("Arr migration cancelled while fetching blocklist");
                }
                break;
            };
            let fetched = resp.records.len();
            all.extend(resp.records);
            if fetched == 0 || (all.len() as u64) >= resp.total_records {
                break;
            }
            if page == MAX_BLOCKLIST_PAGES && (all.len() as u64) < resp.total_records {
                warnings.push(format!(
                    "Blocklist truncated at {} of {} records (safety cap: {} pages)",
                    all.len(),
                    resp.total_records,
                    MAX_BLOCKLIST_PAGES
                ));
            }
        }
        Ok(all)
    }

    async fn fetch_history_paginated(
        &self,
        window: ArrHistoryWindow,
        cancel: &CancellationToken,
        warnings: &mut Vec<String>,
    ) -> Result<Vec<ArrHistoryRecord>> {
        if window == ArrHistoryWindow::None {
            return Ok(Vec::new());
        }
        let cutoff = window
            .max_age_days()
            .map(|days| Utc::now() - ChronoDuration::days(days));
        let mut all = Vec::new();
        let mut fetched_total = 0u64;

        for page in 1..=MAX_HISTORY_PAGES {
            if cancel.is_cancelled() {
                bail!("Arr migration cancelled while fetching history");
            }
            let path = format!(
                "/api/v3/history?page={page}&pageSize={HISTORY_PAGE_SIZE}&sortKey=date&sortDirection=descending"
            );
            let Some(resp) = self
                .get_json_optional_cancellable::<ArrHistoryPage>(&path, warnings, Some(cancel))
                .await
            else {
                if cancel.is_cancelled() {
                    bail!("Arr migration cancelled while fetching history");
                }
                break;
            };
            let page_len = resp.records.len();
            fetched_total += page_len as u64;
            if page_len == 0 {
                break;
            }

            let mut page_has_older = false;
            for rec in resp.records {
                if let Some(cut) = cutoff
                    && let Some(ts) = rec
                        .date
                        .as_deref()
                        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
                        .map(|d| d.with_timezone(&Utc))
                    && ts < cut
                {
                    page_has_older = true;
                    continue;
                }
                all.push(rec);
            }
            if page_has_older || fetched_total >= resp.total_records {
                break;
            }
            if page == MAX_HISTORY_PAGES && fetched_total < resp.total_records {
                warnings.push(format!(
                    "History truncated at {} of {} records (safety cap: {} pages)",
                    all.len(),
                    resp.total_records,
                    MAX_HISTORY_PAGES
                ));
            }
        }
        Ok(all)
    }

    /// Fetches the complete Phase-1 snapshot from Radarr or Sonarr with bounded concurrency
    /// and cooperative cancellation.
    pub async fn fetch_core_snapshot<F>(
        &self,
        expected_kind: Option<ArrSourceKind>,
        cancel: &CancellationToken,
        on_series_progress: F,
    ) -> Result<ArrCoreSnapshot>
    where
        F: Fn(usize, usize) + Send + Sync,
    {
        self.fetch_core_snapshot_with_options(
            expected_kind,
            &ArrFetchOptions::default(),
            cancel,
            on_series_progress,
        )
        .await
    }

    /// Fetches Phase-1 catalog/rules plus optional Phase-2 infrastructure and windowed history.
    pub async fn fetch_core_snapshot_with_options<F>(
        &self,
        expected_kind: Option<ArrSourceKind>,
        opts: &ArrFetchOptions,
        cancel: &CancellationToken,
        on_series_progress: F,
    ) -> Result<ArrCoreSnapshot>
    where
        F: Fn(usize, usize) + Send + Sync,
    {
        if cancel.is_cancelled() {
            bail!("Arr migration cancelled");
        }
        let (detected, status) = tokio::select! {
            biased;
            () = cancel.cancelled() => bail!("Arr migration cancelled"),
            out = self.test_and_detect() => out?,
        };
        let source_kind = Self::resolve_expected_kind(detected, expected_kind)?;
        let mut warnings = Vec::new();
        let c = Some(cancel);

        let root_folders: Vec<ArrRootFolder> = self
            .get_json_limited_cancellable("/api/v3/rootfolder", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, c)
            .await?;
        let tags: Vec<ArrTag> = self
            .get_json_limited_cancellable("/api/v3/tag", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, c)
            .await?;
        let quality_definitions: Vec<ArrQualityDefinition> = self
            .get_json_optional_cancellable("/api/v3/qualitydefinition", &mut warnings, c)
            .await
            .unwrap_or_default();
        let custom_formats: Vec<ArrCustomFormat> = self
            .get_json_optional_cancellable("/api/v3/customformat", &mut warnings, c)
            .await
            .unwrap_or_default();
        let quality_profiles: Vec<ArrQualityProfile> = self
            .get_json_limited_cancellable("/api/v3/qualityprofile", DEFAULT_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, c)
            .await?;
        let delay_profiles: Vec<ArrDelayProfile> = self
            .get_json_optional_cancellable("/api/v3/delayprofile", &mut warnings, c)
            .await
            .unwrap_or_default();
        let release_profiles: Vec<ArrReleaseProfile> = if source_kind.is_sonarr() {
            self.get_json_optional_cancellable("/api/v3/releaseprofile", &mut warnings, c)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let remote_path_mappings: Vec<ArrRemotePathMapping> = self
            .get_json_optional_cancellable("/api/v3/remotepathmapping", &mut warnings, c)
            .await
            .unwrap_or_default();
        let naming_config: Option<ArrNamingConfig> = self
            .get_json_optional_cancellable("/api/v3/config/naming", &mut warnings, c)
            .await;
        let media_management_config: Option<ArrMediaManagementConfig> = self
            .get_json_optional_cancellable("/api/v3/config/mediamanagement", &mut warnings, c)
            .await;
        if cancel.is_cancelled() {
            bail!("Arr migration cancelled");
        }

        let mut collections = Vec::new();
        let mut movies = Vec::new();
        let mut series: Vec<ArrSeries> = Vec::new();
        let mut series_episodes: HashMap<i64, Vec<ArrEpisode>> = HashMap::new();
        let mut series_episode_files: HashMap<i64, Vec<ArrEpisodeFile>> = HashMap::new();
        let exclusions: Vec<ArrImportExclusion>;

        if source_kind.is_sonarr() {
            series = self
                .get_json_limited_cancellable("/api/v3/series", BULK_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, c)
                .await?;
            let total = series.len();
            let series_ids: Vec<i64> = series.iter().map(|s| s.id).collect();
            let mut completed = 0usize;
            let mut fetches = stream::iter(series_ids.into_iter().map(|sid| {
                let client = self.clone();
                let tok = cancel.clone();
                async move {
                    let eps: Vec<ArrEpisode> = client
                        .get_json_limited_cancellable(
                            &format!("/api/v3/episode?seriesId={sid}"),
                            BULK_MAX_RESPONSE_BYTES,
                            REQUEST_TIMEOUT,
                            Some(&tok),
                        )
                        .await?;
                    let files: Vec<ArrEpisodeFile> = client
                        .get_json_limited_cancellable(
                            &format!("/api/v3/episodefile?seriesId={sid}"),
                            BULK_MAX_RESPONSE_BYTES,
                            REQUEST_TIMEOUT,
                            Some(&tok),
                        )
                        .await?;
                    Ok::<_, anyhow::Error>((sid, eps, files))
                }
            }))
            .buffer_unordered(SERIES_FETCH_CONCURRENCY);

            while let Some(res) = fetches.next().await {
                let (sid, eps, files) = res?;
                series_episodes.insert(sid, eps);
                series_episode_files.insert(sid, files);
                completed += 1;
                on_series_progress(completed, total);
            }

            exclusions = self
                .get_json_optional_cancellable("/api/v3/importlistexclusion", &mut warnings, c)
                .await
                .unwrap_or_default();
        } else {
            movies = self
                .get_json_limited_cancellable("/api/v3/movie", BULK_MAX_RESPONSE_BYTES, REQUEST_TIMEOUT, c)
                .await?;
            collections = self
                .get_json_optional_cancellable("/api/v3/collection", &mut warnings, c)
                .await
                .unwrap_or_default();
            exclusions = self
                .get_json_optional_cancellable("/api/v3/exclusions", &mut warnings, c)
                .await
                .unwrap_or_default();
        }
        if cancel.is_cancelled() {
            bail!("Arr migration cancelled");
        }

        let blocklist = self.fetch_blocklist_paginated(cancel, &mut warnings).await?;

        let mut phase2 = ArrPhase2Snapshot::default();
        if opts.include_download_clients {
            phase2.download_clients = self
                .get_json_optional_cancellable("/api/v3/downloadclient", &mut warnings, c)
                .await
                .unwrap_or_default();
        }
        if opts.include_indexers {
            phase2.indexers = self
                .get_json_optional_cancellable("/api/v3/indexer", &mut warnings, c)
                .await
                .unwrap_or_default();
        }
        if opts.include_notifications {
            phase2.notifications = self
                .get_json_optional_cancellable("/api/v3/notification", &mut warnings, c)
                .await
                .unwrap_or_default();
        }
        if opts.include_import_lists {
            phase2.import_lists = self
                .get_json_optional_cancellable("/api/v3/importlist", &mut warnings, c)
                .await
                .unwrap_or_default();
        }
        if opts.history_window != ArrHistoryWindow::None {
            phase2.history = self
                .fetch_history_paginated(opts.history_window, cancel, &mut warnings)
                .await?;
        }
        if cancel.is_cancelled() {
            bail!("Arr migration cancelled");
        }

        Ok(ArrCoreSnapshot {
            source_kind,
            status,
            root_folders,
            tags,
            quality_definitions,
            custom_formats,
            quality_profiles,
            delay_profiles,
            release_profiles,
            remote_path_mappings,
            naming_config,
            media_management_config,
            collections,
            movies,
            series,
            series_episodes,
            series_episode_files,
            exclusions,
            blocklist,
            phase2,
            warnings,
        })
    }
}
