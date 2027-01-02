//! Jimaku.cc Japanese (`ja`-only) anime subtitle provider adapter.
//!
//! Capabilities strictly declare `restricted_languages: Some(&["ja"])` so non-Japanese queries
//! return `Ok(vec![])` immediately with zero HTTP requests (preserving its `25 RPM` quota).
//! Skips `.rar` and `.7z` entries; unpacks `.zip` archives through bounded pure-Rust extraction.

use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use reqwest::Method;
use secrecy::ExposeSecret;
use serde::Deserialize;
use url::Url;

use marquee_domain::enums::{SubtitleFormat, SubtitleProviderType};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, extract_subtitle_payload_async,
    infer_subtitle_format_from_name, insert_header_secret, map_common_error_status,
    parse_json_body, query_wants_language, send_with_manual_redirects,
    subtitle_provider_capabilities, validate_provider_download_url, validate_provider_url,
};

/// Jimaku.cc Japanese-only anime subtitle client (`Authorization: <key>`).
pub struct JimakuProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
    entry_cache: Cache<i64, i64>,
}

#[derive(Deserialize)]
struct JimakuEntry {
    id: i64,
}

#[derive(Deserialize)]
struct JimakuFile {
    name: String,
    url: String,
}

impl JimakuProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::Jimaku);
        let raw_base = if cfg.base_url.trim().is_empty() {
            caps.default_base_url
        } else {
            cfg.base_url.trim()
        };
        let api_base_url = validate_provider_url(raw_base, allow_loopback(&cfg))?;
        if cfg
            .api_key
            .as_ref()
            .is_none_or(|k| k.expose_secret().trim().is_empty())
        {
            return Err(SubtitleProviderError::InvalidConfig(
                "Jimaku.cc requires an API key".to_string(),
            ));
        }
        Ok(Self {
            cfg,
            api_base_url,
            http_factory,
            resilience,
            entry_cache: Cache::builder()
                .max_capacity(512)
                .time_to_live(Duration::from_secs(24 * 3600))
                .build(),
        })
    }

    fn auth_headers(&self) -> Result<reqwest::header::HeaderMap, SubtitleProviderError> {
        let mut h = build_std_headers(&self.cfg.user_agent);
        if let Some(ref k) = self.cfg.api_key {
            insert_header_secret(&mut h, "authorization", k.expose_secret())?;
        }
        Ok(h)
    }

    async fn resolve_entry_id(&self, anilist_id: i64) -> Result<Option<i64>, SubtitleProviderError> {
        if let Some(id) = self.entry_cache.get(&anilist_id).await {
            return Ok(Some(id));
        }
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = Url::parse(&format!(
            "{}/entries/search",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid Jimaku URL".to_string()))?;
        url.query_pairs_mut()
            .append_pair("anilist_id", &anilist_id.to_string());
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::Jimaku, self.api_base_url.as_str());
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
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "Jimaku"));
        }
        let entries: Vec<JimakuEntry> = parse_json_body(&bytes, "Jimaku")?;
        if let Some(first) = entries.first() {
            self.entry_cache.insert(anilist_id, first.id).await;
            Ok(Some(first.id))
        } else {
            Ok(None)
        }
    }
}

#[async_trait]
impl SubtitleProvider for JimakuProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::Jimaku
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::Jimaku)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        // Probe Cowboy Bebop AniList ID (1).
        match self.resolve_entry_id(1).await {
            Ok(_) => Ok("Connected to Jimaku.cc (Japanese subtitles only)".to_string()),
            Err(err) => Err(err),
        }
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        // Strictly skip non-Japanese requests without spending Jimaku's 25 RPM quota.
        if !query.languages.is_empty() && !query_wants_language(query, "ja") {
            return Ok(Vec::new());
        }
        let Some(anilist_id) = query.anilist_id else {
            return Ok(Vec::new());
        };
        let Some(entry_id) = self.resolve_entry_id(anilist_id).await? else {
            return Ok(Vec::new());
        };
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = Url::parse(&format!(
            "{}/entries/{entry_id}/files",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid Jimaku URL".to_string()))?;
        if let Some(ep) = query.episode {
            url.query_pairs_mut().append_pair("episode", &ep.to_string());
        }
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::Jimaku, self.api_base_url.as_str());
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
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "Jimaku"));
        }
        let files: Vec<JimakuFile> = parse_json_body(&bytes, "Jimaku")?;
        let mut hits = Vec::new();
        for f in files {
            let lower = f.name.to_ascii_lowercase();
            // Skip `.rar` and `.7z` archives (zero C extraction dependencies).
            if lower.ends_with(".rar") || lower.ends_with(".7z") {
                continue;
            }
            let fmt = infer_subtitle_format_from_name(&f.name).unwrap_or(SubtitleFormat::Ass);
            hits.push(ProviderSubtitleHit {
                provider_type: SubtitleProviderType::Jimaku,
                provider_sub_id: format!("{entry_id}:{}", f.name),
                language: "ja".to_string(),
                format: fmt,
                release_name: f.name,
                forced: false,
                hearing_impaired: false,
                moviehash_match: false,
                matched_by_id: true,
                season: None,
                episode: query.episode,
                download_token: f.url,
                uploader: None,
                download_count: None,
            });
        }
        Ok(hits)
    }

    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        target_season: Option<u32>,
        target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError> {
        let dl_url = validate_provider_download_url(
            &hit.download_token,
            &[&self.api_base_url],
            &["jimaku.cc"],
            allow_loopback(&self.cfg),
        )?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let headers = build_std_headers(&self.cfg.user_agent);
        let rate_key = build_rate_limit_key(SubtitleProviderType::Jimaku, self.api_base_url.as_str());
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
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "Jimaku download"));
        }
        let (raw_bytes, format, filename) = extract_subtitle_payload_async(
            bytes,
            Some(hit.release_name.clone()),
            target_season,
            target_episode,
        )
        .await?;
        Ok(DownloadedSubtitle {
            raw_bytes,
            format,
            filename,
            quota_remaining: None,
            quota_reset_at: None,
        })
    }
}
