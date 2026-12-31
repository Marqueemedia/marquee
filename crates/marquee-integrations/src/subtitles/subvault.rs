//! Subvault (formerly Gestdown) TV / Addic7ed proxy provider adapter.
//!
//! Zero-key REST API (`https://api.subvault.tv`, configurable `base_url`). Caches
//! `tvdb_id` -> `show_unique_id` mappings for 7 days in an instance-owned `moka` cache.
//! Quirk: HTTP `423 Locked` means upstream Addic7ed cache refresh is in progress — mapped to
//! transient [`SubtitleProviderError::RateLimited`] with `retry_after_secs: 15`.

use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use url::Url;

use marquee_domain::enums::{MediaType, SubtitleFormat, SubtitleProviderType};
use marquee_domain::subtitles::{canonicalize_subtitle_language, to_subvault_iso639_2b};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, map_common_error_status, parse_json_body,
    send_with_manual_redirects, subtitle_provider_capabilities, validate_provider_download_url,
    validate_provider_url,
};

/// Subvault (ex-Gestdown) TV subtitle proxy client.
pub struct SubvaultProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
    show_id_cache: Cache<i64, String>,
}

#[derive(Deserialize)]
struct ShowLookupResponse {
    #[serde(default)]
    shows: Vec<ShowEntry>,
}

#[derive(Deserialize)]
struct ShowEntry {
    id: String,
}

#[derive(Deserialize)]
struct EpisodeSubtitlesResponse {
    #[serde(default, alias = "matchingSubtitles")]
    matching_subtitles: Vec<SubvaultSubtitle>,
}

#[derive(Deserialize)]
struct SubvaultSubtitle {
    #[serde(alias = "subtitleId")]
    subtitle_id: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default, alias = "hearingImpaired")]
    hearing_impaired: Option<bool>,
    #[serde(default, alias = "downloadCount")]
    download_count: Option<u64>,
    #[serde(default, alias = "downloadUri")]
    download_uri: Option<String>,
}

impl SubvaultProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::Subvault);
        let raw_base = if cfg.base_url.trim().is_empty() {
            caps.default_base_url
        } else {
            cfg.base_url.trim()
        };
        let api_base_url = validate_provider_url(raw_base, allow_loopback(&cfg))?;
        Ok(Self {
            cfg,
            api_base_url,
            http_factory,
            resilience,
            show_id_cache: Cache::builder()
                .max_capacity(512)
                .time_to_live(Duration::from_secs(7 * 24 * 3600))
                .build(),
        })
    }

    async fn resolve_show_id(&self, tvdb_id: i64) -> Result<Option<String>, SubtitleProviderError> {
        if let Some(id) = self.show_id_cache.get(&tvdb_id).await {
            return Ok(Some(id));
        }
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let url = Url::parse(&format!(
            "{}/shows/external/tvdb/{tvdb_id}",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid Subvault URL".to_string()))?;
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::Subvault, self.api_base_url.as_str());
        let (status, resp_headers, bytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            self.capabilities().default_rps,
            Method::GET,
            url,
            &headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_JSON_BYTES,
        )
        .await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::LOCKED {
            return Err(SubtitleProviderError::RateLimited {
                retry_after_secs: 15,
            });
        }
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "Subvault"));
        }
        let parsed: ShowLookupResponse = parse_json_body(&bytes, "Subvault")?;
        if let Some(first) = parsed.shows.into_iter().next() {
            self.show_id_cache.insert(tvdb_id, first.id.clone()).await;
            Ok(Some(first.id))
        } else {
            Ok(None)
        }
    }
}

#[async_trait]
impl SubtitleProvider for SubvaultProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::Subvault
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::Subvault)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        // Probe Breaking Bad TVDB ID (81189).
        match self.resolve_show_id(81189).await {
            Ok(Some(_)) => Ok("Connected to Subvault TV subtitle proxy".to_string()),
            Ok(None) => Ok("Subvault reachable".to_string()),
            Err(err) => Err(err),
        }
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        if matches!(query.media_type, Some(MediaType::Movie)) {
            return Ok(Vec::new());
        }
        let (Some(tvdb_id), Some(season), Some(episode)) =
            (query.tvdb_id, query.season, query.episode)
        else {
            return Ok(Vec::new());
        };
        let Some(show_id) = self.resolve_show_id(tvdb_id).await? else {
            return Ok(Vec::new());
        };
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::Subvault, self.api_base_url.as_str());

        let wanted_langs: Vec<String> = if query.languages.is_empty() {
            vec!["en".to_string()]
        } else {
            query.languages.clone()
        };
        let mut hits = Vec::new();
        for lang_req in wanted_langs {
            let iso2b = to_subvault_iso639_2b(&lang_req);
            let url = Url::parse(&format!(
                "{}/subtitles/get/{show_id}/{season}/{episode}/{iso2b}",
                self.api_base_url.as_str().trim_end_matches('/')
            ))
            .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid Subvault URL".to_string()))?;
            let (status, resp_headers, bytes) = send_with_manual_redirects(
                &client,
                &self.resilience,
                &rate_key,
                self.capabilities().default_rps,
                Method::GET,
                url,
                &headers,
                None,
                allow_loopback(&self.cfg),
                MAX_SUBTITLE_JSON_BYTES,
            )
            .await?;
            if status == StatusCode::NOT_FOUND {
                continue;
            }
            if status == StatusCode::LOCKED {
                return Err(SubtitleProviderError::RateLimited {
                    retry_after_secs: 15,
                });
            }
            if !status.is_success() {
                return Err(map_common_error_status(status, &resp_headers, "Subvault"));
            }
            let parsed: EpisodeSubtitlesResponse = parse_json_body(&bytes, "Subvault")?;
            for sub in parsed.matching_subtitles {
                let lang = sub
                    .language
                    .as_deref()
                    .and_then(canonicalize_subtitle_language)
                    .or_else(|| canonicalize_subtitle_language(&lang_req))
                    .unwrap_or_else(|| "und".to_string());
                let release_name = sub.version.unwrap_or_default();
                let dl_token = sub
                    .download_uri
                    .unwrap_or_else(|| format!("/subtitles/download/{}", sub.subtitle_id));
                hits.push(ProviderSubtitleHit {
                    provider_type: SubtitleProviderType::Subvault,
                    provider_sub_id: sub.subtitle_id,
                    language: lang,
                    format: SubtitleFormat::Srt,
                    release_name,
                    forced: false,
                    hearing_impaired: sub.hearing_impaired.unwrap_or(false),
                    moviehash_match: false,
                    matched_by_id: true,
                    season: Some(season),
                    episode: Some(episode),
                    download_token: dl_token,
                    uploader: None,
                    download_count: sub.download_count,
                });
            }
        }
        Ok(hits)
    }

    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        _target_season: Option<u32>,
        _target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError> {
        let dl_raw = if hit.download_token.starts_with("http://")
            || hit.download_token.starts_with("https://")
        {
            hit.download_token.clone()
        } else {
            format!(
                "{}/{}",
                self.api_base_url.as_str().trim_end_matches('/'),
                hit.download_token.trim_start_matches('/')
            )
        };
        let dl_url = validate_provider_download_url(
            &dl_raw,
            &[&self.api_base_url],
            &["subvault.tv"],
            allow_loopback(&self.cfg),
        )?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::Subvault, self.api_base_url.as_str());
        let (status, resp_headers, bytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            self.capabilities().default_rps,
            Method::GET,
            dl_url,
            &headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_DOWNLOAD_BYTES,
        )
        .await?;
        if status == StatusCode::LOCKED {
            return Err(SubtitleProviderError::RateLimited {
                retry_after_secs: 15,
            });
        }
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "Subvault download"));
        }
        Ok(DownloadedSubtitle {
            raw_bytes: bytes,
            format: SubtitleFormat::Srt,
            filename: (!hit.release_name.is_empty()).then(|| format!("{}.srt", hit.release_name)),
            quota_remaining: None,
            quota_reset_at: None,
        })
    }
}
