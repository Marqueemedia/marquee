//! SubSource REST v1 provider adapter (`https://api.subsource.net/api/v1`, `X-API-Key`).
//!
//! Modern JSON REST provider replacing legacy XML Podnapisi (`60 RPM` free tier). Caches
//! `imdb_id`/`title` -> `movieId` lookups for 24h in an instance-owned `moka` cache.

use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use reqwest::Method;
use secrecy::ExposeSecret;
use serde::Deserialize;
use url::Url;

use marquee_domain::enums::{MediaType, SubtitleFormat, SubtitleProviderType};
use marquee_domain::parser::parse_release_name;
use marquee_domain::subtitles::{canonicalize_subtitle_language, to_subsource_lang_name};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, ensure_tt_imdb, extract_subtitle_payload_async,
    infer_subtitle_format_from_name, insert_header_secret, map_common_error_status,
    parse_json_body, send_with_manual_redirects, subtitle_provider_capabilities,
    validate_provider_url,
};

/// SubSource REST v1 client with instance-owned 24h `movieId` lookup cache.
pub struct SubSourceProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
    movie_id_cache: Cache<String, i64>,
}

#[derive(Deserialize)]
struct SubSourceMovieSearchResponse {
    #[serde(default)]
    data: Vec<SubSourceMovie>,
}

#[derive(Deserialize)]
struct SubSourceMovie {
    #[serde(alias = "movieId")]
    id: i64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default, alias = "releaseYear")]
    release_year: Option<i32>,
}

#[derive(Deserialize)]
struct SubSourceListResponse {
    #[serde(default)]
    data: Vec<SubSourceSubtitle>,
}

#[derive(Deserialize)]
struct SubSourceSubtitle {
    #[serde(alias = "subtitleId")]
    id: i64,
    #[serde(default)]
    language: Option<String>,
    #[serde(default, alias = "releaseInfo")]
    release_info: Vec<String>,
    #[serde(default)]
    release: Option<String>,
    #[serde(default, alias = "hearingImpaired")]
    hearing_impaired: Option<bool>,
    #[serde(default)]
    downloads: Option<u64>,
    #[serde(default)]
    author: Option<String>,
}

impl SubSourceProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::SubSource);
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
                "SubSource requires an API key".to_string(),
            ));
        }
        Ok(Self {
            cfg,
            api_base_url,
            http_factory,
            resilience,
            movie_id_cache: Cache::builder()
                .max_capacity(512)
                .time_to_live(Duration::from_secs(24 * 3600))
                .build(),
        })
    }

    fn auth_headers(&self) -> Result<reqwest::header::HeaderMap, SubtitleProviderError> {
        let mut h = build_std_headers(&self.cfg.user_agent);
        if let Some(ref k) = self.cfg.api_key {
            insert_header_secret(&mut h, "x-api-key", k.expose_secret())?;
        }
        Ok(h)
    }

    async fn resolve_movie_id(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Option<(i64, bool)>, SubtitleProviderError> {
        let tt_opt = query.imdb_id.as_deref().and_then(ensure_tt_imdb);
        let used_imdb = tt_opt.is_some();
        let cache_key = if let Some(ref tt) = tt_opt {
            format!("imdb:{tt}")
        } else if !query.title.trim().is_empty() {
            format!("text:{}:{}", query.title.trim().to_ascii_lowercase(), query.year.unwrap_or(0))
        } else {
            return Ok(None);
        };
        if let Some(id) = self.movie_id_cache.get(&cache_key).await {
            return Ok(Some((id, used_imdb)));
        }

        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = Url::parse(&format!(
            "{}/movies/search",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid SubSource URL".to_string()))?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(ref tt) = tt_opt {
                pairs.append_pair("searchType", "imdb");
                pairs.append_pair("imdb", tt);
            } else {
                pairs.append_pair("searchType", "text");
                pairs.append_pair("q", query.title.trim());
            }
        }
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubSource, self.api_base_url.as_str());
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
            return Err(map_common_error_status(status, &resp_headers, "SubSource"));
        }
        let parsed: SubSourceMovieSearchResponse = parse_json_body(&bytes, "SubSource")?;
        let picked = if let Some(y) = query.year {
            parsed
                .data
                .iter()
                .find(|m| m.release_year == Some(y))
                .or_else(|| parsed.data.first())
        } else {
            parsed.data.first()
        };
        if let Some(m) = picked {
            let _ = &m.title;
            self.movie_id_cache.insert(cache_key, m.id).await;
            Ok(Some((m.id, used_imdb)))
        } else {
            Ok(None)
        }
    }
}

#[async_trait]
impl SubtitleProvider for SubSourceProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::SubSource
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::SubSource)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let url = Url::parse(&format!(
            "{}/subtitles/recent",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid SubSource URL".to_string()))?;
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubSource, self.api_base_url.as_str());
        let (status, resp_headers, _) = send_with_manual_redirects(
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
            return Err(map_common_error_status(status, &resp_headers, "SubSource"));
        }
        Ok("Connected to SubSource REST v1".to_string())
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        let Some((movie_id, matched_by_id)) = self.resolve_movie_id(query).await? else {
            return Ok(Vec::new());
        };
        let is_tv = !matches!(query.media_type, Some(MediaType::Movie))
            && (query.season.is_some() || query.episode.is_some());
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubSource, self.api_base_url.as_str());

        let wanted_langs: Vec<String> = if query.languages.is_empty() {
            vec!["en".to_string()]
        } else {
            query.languages.clone()
        };
        let mut hits = Vec::new();
        for lang_req in wanted_langs {
            let mut url = Url::parse(&format!(
                "{}/subtitles",
                self.api_base_url.as_str().trim_end_matches('/')
            ))
            .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid SubSource URL".to_string()))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("movieId", &movie_id.to_string());
                pairs.append_pair("language", &to_subsource_lang_name(&lang_req));
                if let Some(s) = query.season
                    && is_tv
                {
                    pairs.append_pair("season", &s.to_string());
                }
            }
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
                return Err(map_common_error_status(status, &resp_headers, "SubSource"));
            }
            let parsed: SubSourceListResponse = parse_json_body(&bytes, "SubSource")?;
            for sub in parsed.data {
                let release_name = sub
                    .release_info
                    .into_iter()
                    .next()
                    .or(sub.release)
                    .unwrap_or_default();
                if is_tv
                    && let Some(te) = query.episode
                {
                    let parsed_rel = parse_release_name(&release_name);
                    if let Some(ce) = parsed_rel.episode.and_then(|v| u32::try_from(v).ok())
                        && ce != te
                    {
                        continue;
                    }
                }
                let lang = sub
                    .language
                    .as_deref()
                    .and_then(canonicalize_subtitle_language)
                    .or_else(|| canonicalize_subtitle_language(&lang_req))
                    .unwrap_or_else(|| "und".to_string());
                let format = infer_subtitle_format_from_name(&release_name)
                    .unwrap_or(SubtitleFormat::Srt);
                hits.push(ProviderSubtitleHit {
                    provider_type: SubtitleProviderType::SubSource,
                    provider_sub_id: sub.id.to_string(),
                    language: lang,
                    format,
                    release_name,
                    forced: false,
                    hearing_impaired: sub.hearing_impaired.unwrap_or(false),
                    moviehash_match: false,
                    matched_by_id,
                    season: None,
                    episode: None,
                    download_token: sub.id.to_string(),
                    uploader: sub.author,
                    download_count: sub.downloads,
                });
            }
        }
        Ok(hits)
    }

    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        target_season: Option<u32>,
        target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError> {
        let sub_id: i64 = hit.download_token.trim().parse().map_err(|_| {
            SubtitleProviderError::InvalidConfig("Invalid SubSource subtitle ID".to_string())
        })?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let url = Url::parse(&format!(
            "{}/subtitles/{sub_id}/download",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid SubSource download URL".to_string()))?;
        let headers = self.auth_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::SubSource, self.api_base_url.as_str());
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
            MAX_SUBTITLE_DOWNLOAD_BYTES,
        )
        .await?;
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "SubSource download"));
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
