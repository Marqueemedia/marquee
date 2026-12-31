//! OpenSubtitles.com REST v1 provider adapter.
//!
//! Quirks: TV/Anime episodes MUST send `parent_imdb_id`/`parent_tmdb_id` (not `imdb_id`/`tmdb_id`);
//! `POST /download` requires a cached JWT from `POST /login` (`1 RPS` login gate, dynamic VIP
//! `base_url` bare host strictly validated against `*.opensubtitles.com`); HTTP `406 Not
//! Acceptable` (and `429` or `remaining == 0`) signals quota exhaustion, never a circuit fault.
//! Never use retired XML-RPC `api.opensubtitles.org`.

use std::time::Duration;

use async_trait::async_trait;
use moka::future::Cache;
use reqwest::{Method, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use marquee_domain::enums::{
    HearingImpairedPolicy, MediaType, SubtitleFormat, SubtitleProviderType,
};
use marquee_domain::subtitles::{canonicalize_subtitle_language, to_opensubtitles_lang_code};

use crate::http::HttpClientFactory;
use crate::resilience::HttpResilience;

use super::{
    DownloadedSubtitle, MAX_SUBTITLE_DOWNLOAD_BYTES, MAX_SUBTITLE_JSON_BYTES,
    ProviderSubtitleHit, SubtitleProvider, SubtitleProviderCapabilities, SubtitleProviderConfig,
    SubtitleProviderError, SubtitleSearchQuery, allow_loopback, build_rate_limit_key,
    build_std_headers, client_for_config, infer_subtitle_format_from_name, insert_bearer_auth,
    insert_header_secret, map_common_error_status, parse_json_body, parse_reset_time_utc,
    send_with_manual_redirects, strip_imdb_prefix, subtitle_provider_capabilities,
    validate_provider_url,
};

#[derive(Clone)]
struct CachedSession {
    token: SecretString,
    api_base_url: String,
}

/// OpenSubtitles.com REST v1 client with instance-owned 24h JWT + VIP host caching.
pub struct OpenSubtitlesProvider {
    cfg: SubtitleProviderConfig,
    api_base_url: Url,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
    session_cache: Cache<String, CachedSession>,
}

#[derive(Deserialize)]
struct LoginResponse {
    token: String,
    #[serde(default)]
    base_url: Option<String>,
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    data: Vec<SearchDataItem>,
}

#[derive(Deserialize)]
struct SearchDataItem {
    #[serde(default)]
    attributes: SearchAttributes,
}

#[derive(Default, Deserialize)]
struct SearchAttributes {
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    release: Option<String>,
    #[serde(default)]
    foreign_parts_only: Option<bool>,
    #[serde(default)]
    hearing_impaired: Option<bool>,
    #[serde(default)]
    moviehash_match: Option<bool>,
    #[serde(default)]
    download_count: Option<u64>,
    #[serde(default)]
    uploader: Option<UploaderInfo>,
    #[serde(default)]
    feature_details: Option<FeatureDetails>,
    #[serde(default)]
    files: Vec<SubtitleFileRef>,
}

#[derive(Deserialize)]
struct FeatureDetails {
    #[serde(default)]
    season_number: Option<u32>,
    #[serde(default)]
    episode_number: Option<u32>,
}

#[derive(Deserialize)]
struct UploaderInfo {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct SubtitleFileRef {
    file_id: i64,
    #[serde(default)]
    file_name: Option<String>,
}

#[derive(Deserialize)]
struct DownloadResponse {
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default)]
    remaining: Option<i32>,
    #[serde(default)]
    reset_time_utc: Option<String>,
}

fn normalize_vip_base_url(fallback: &str, raw_host: Option<&str>, allow_loopback_flag: bool) -> String {
    let Some(host_raw) = raw_host.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback.trim_end_matches('/').to_string();
    };
    if allow_loopback_flag && (host_raw.starts_with("http://") || host_raw.starts_with("https://")) {
        return host_raw.trim_end_matches('/').to_string();
    }
    let lower = host_raw.to_ascii_lowercase();
    let is_valid_os_host = (lower == "api.opensubtitles.com" || lower.ends_with(".opensubtitles.com"))
        && !lower.contains('/')
        && !lower.contains(':')
        && !lower.contains('@')
        && !lower.chars().any(char::is_whitespace);
    if is_valid_os_host {
        format!("https://{lower}/api/v1")
    } else {
        fallback.trim_end_matches('/').to_string()
    }
}

impl OpenSubtitlesProvider {
    pub fn new(
        cfg: SubtitleProviderConfig,
        http_factory: HttpClientFactory,
        resilience: HttpResilience,
    ) -> Result<Self, SubtitleProviderError> {
        let caps = subtitle_provider_capabilities(SubtitleProviderType::OpenSubtitles);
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
                "OpenSubtitles.com requires an API key".to_string(),
            ));
        }
        Ok(Self {
            cfg,
            api_base_url,
            http_factory,
            resilience,
            session_cache: Cache::builder()
                .max_capacity(4)
                .time_to_live(Duration::from_secs(20 * 3600))
                .build(),
        })
    }

    fn base_headers(&self) -> Result<reqwest::header::HeaderMap, SubtitleProviderError> {
        let mut h = build_std_headers(&self.cfg.user_agent);
        if let Some(ref k) = self.cfg.api_key {
            insert_header_secret(&mut h, "api-key", k.expose_secret())?;
        }
        Ok(h)
    }

    async fn ensure_session(&self) -> Result<CachedSession, SubtitleProviderError> {
        if let Some(cached) = self.session_cache.get("jwt").await {
            return Ok(cached);
        }
        let (Some(username), Some(password)) = (
            self.cfg.username.as_deref().filter(|s| !s.trim().is_empty()),
            self.cfg.password.as_ref().filter(|p| !p.expose_secret().is_empty()),
        ) else {
            return Err(SubtitleProviderError::AuthFailed(
                "OpenSubtitles.com username and password are required for downloads".to_string(),
            ));
        };
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let url = Url::parse(&format!("{}/login", self.api_base_url.as_str().trim_end_matches('/')))
            .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid login URL".to_string()))?;
        let headers = self.base_headers()?;
        let body = json!({
            "username": username.trim(),
            "password": password.expose_secret(),
        });
        let rate_key = format!("{}:login", build_rate_limit_key(SubtitleProviderType::OpenSubtitles, self.api_base_url.as_str()));
        let (status, resp_headers, bytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &rate_key,
            1,
            Method::POST,
            url,
            &headers,
            Some(&body),
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_JSON_BYTES,
        )
        .await?;
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "OpenSubtitles"));
        }
        let parsed: LoginResponse = parse_json_body(&bytes, "OpenSubtitles")?;
        let vip_base = normalize_vip_base_url(
            self.api_base_url.as_str(),
            parsed.base_url.as_deref(),
            allow_loopback(&self.cfg),
        );
        let session = CachedSession {
            token: SecretString::from(parsed.token),
            api_base_url: vip_base,
        };
        self.session_cache.insert("jwt".to_string(), session.clone()).await;
        Ok(session)
    }
}

#[async_trait]
impl SubtitleProvider for OpenSubtitlesProvider {
    fn provider_type(&self) -> SubtitleProviderType {
        SubtitleProviderType::OpenSubtitles
    }

    fn capabilities(&self) -> SubtitleProviderCapabilities {
        subtitle_provider_capabilities(SubtitleProviderType::OpenSubtitles)
    }

    async fn test_connection(&self) -> Result<String, SubtitleProviderError> {
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        if self.cfg.username.as_deref().is_some_and(|u| !u.trim().is_empty())
            && self.cfg.password.is_some()
        {
            self.session_cache.invalidate("jwt").await;
            let sess = self.ensure_session().await?;
            return Ok(format!("Authenticated (endpoint {})", sess.api_base_url));
        }
        let url = Url::parse(&format!(
            "{}/infos/languages",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid OpenSubtitles URL".to_string()))?;
        let headers = self.base_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::OpenSubtitles, self.api_base_url.as_str());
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
            return Err(map_common_error_status(status, &resp_headers, "OpenSubtitles"));
        }
        Ok("API key valid (add account credentials for full download quota)".to_string())
    }

    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError> {
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let mut url = Url::parse(&format!(
            "{}/subtitles",
            self.api_base_url.as_str().trim_end_matches('/')
        ))
        .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid OpenSubtitles URL".to_string()))?;

        let is_episode = !matches!(query.media_type, Some(MediaType::Movie))
            && (query.season.is_some() || query.episode.is_some());
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(ref hash) = query.moviehash
                && hash.len() == 16
            {
                pairs.append_pair("moviehash", hash);
            }
            if is_episode {
                if let Some(ref imdb) = query.imdb_id
                    && let Some(digits) = strip_imdb_prefix(imdb)
                {
                    pairs.append_pair("parent_imdb_id", &digits);
                }
                if let Some(tmdb) = query.tmdb_id {
                    pairs.append_pair("parent_tmdb_id", &tmdb.to_string());
                }
                if let Some(s) = query.season {
                    pairs.append_pair("season_number", &s.to_string());
                }
                if let Some(e) = query.episode {
                    pairs.append_pair("episode_number", &e.to_string());
                }
            } else {
                if let Some(ref imdb) = query.imdb_id
                    && let Some(digits) = strip_imdb_prefix(imdb)
                {
                    pairs.append_pair("imdb_id", &digits);
                }
                if let Some(tmdb) = query.tmdb_id {
                    pairs.append_pair("tmdb_id", &tmdb.to_string());
                }
            }
            if !query.languages.is_empty() {
                let langs: Vec<String> = query
                    .languages
                    .iter()
                    .map(|l| to_opensubtitles_lang_code(l))
                    .collect();
                pairs.append_pair("languages", &langs.join(","));
            }
            let hi = match query.hearing_impaired {
                HearingImpairedPolicy::Only => "only",
                HearingImpairedPolicy::Exclude => "exclude",
                _ => "include",
            };
            pairs.append_pair("hearing_impaired", hi);
            pairs.append_pair(
                "foreign_parts_only",
                if query.forced { "only" } else { "exclude" },
            );
            if query.imdb_id.is_none() && query.tmdb_id.is_none() && !query.title.trim().is_empty() {
                pairs.append_pair("query", query.title.trim());
            }
        }

        let headers = self.base_headers()?;
        let rate_key = build_rate_limit_key(SubtitleProviderType::OpenSubtitles, self.api_base_url.as_str());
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
        if status == StatusCode::NOT_ACCEPTABLE {
            let parsed = serde_json::from_slice::<DownloadResponse>(&bytes).ok();
            return Err(SubtitleProviderError::QuotaExhausted {
                reset_at: parsed
                    .as_ref()
                    .and_then(|p| parse_reset_time_utc(p.reset_time_utc.as_deref())),
                remaining: parsed.and_then(|p| p.remaining).or(Some(0)),
            });
        }
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "OpenSubtitles"));
        }
        let parsed: SearchResponse = parse_json_body(&bytes, "OpenSubtitles")?;
        let mut hits = Vec::new();
        for item in parsed.data {
            let attr = item.attributes;
            let Some(file) = attr.files.into_iter().next() else {
                continue;
            };
            let lang = attr
                .language
                .as_deref()
                .and_then(canonicalize_subtitle_language)
                .unwrap_or_else(|| "und".to_string());
            let release_name = attr
                .release
                .or_else(|| file.file_name.clone())
                .unwrap_or_default();
            let format = file
                .file_name
                .as_deref()
                .and_then(infer_subtitle_format_from_name)
                .unwrap_or(SubtitleFormat::Srt);
            hits.push(ProviderSubtitleHit {
                provider_type: SubtitleProviderType::OpenSubtitles,
                provider_sub_id: file.file_id.to_string(),
                language: lang,
                format,
                release_name,
                forced: attr.foreign_parts_only.unwrap_or(false),
                hearing_impaired: attr.hearing_impaired.unwrap_or(false),
                moviehash_match: attr.moviehash_match.unwrap_or(false),
                matched_by_id: query.moviehash.is_some()
                    || query.imdb_id.is_some()
                    || query.tmdb_id.is_some()
                    || attr.moviehash_match.unwrap_or(false),
                season: attr.feature_details.as_ref().and_then(|f| f.season_number),
                episode: attr.feature_details.as_ref().and_then(|f| f.episode_number),
                download_token: file.file_id.to_string(),
                uploader: attr.uploader.and_then(|u| u.name),
                download_count: attr.download_count,
            });
        }
        Ok(hits)
    }

    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        _target_season: Option<u32>,
        _target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError> {
        let file_id: i64 = hit.download_token.trim().parse().map_err(|_| {
            SubtitleProviderError::InvalidConfig("Invalid OpenSubtitles file_id".to_string())
        })?;
        let mut session = self.ensure_session().await?;
        let client = client_for_config(&self.http_factory, &self.cfg).await?;
        let body = json!({ "file_id": file_id });
        let mut rate_key =
            build_rate_limit_key(SubtitleProviderType::OpenSubtitles, &session.api_base_url);
        let (mut status, mut resp_headers, mut bytes) = {
            let dl_url = Url::parse(&format!(
                "{}/download",
                session.api_base_url.trim_end_matches('/')
            ))
            .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid download URL".to_string()))?;
            let mut headers = self.base_headers()?;
            insert_bearer_auth(&mut headers, session.token.expose_secret())?;
            send_with_manual_redirects(
                &client,
                &self.resilience,
                &rate_key,
                self.capabilities().default_rps,
                Method::POST,
                dl_url,
                &headers,
                Some(&body),
                allow_loopback(&self.cfg),
                MAX_SUBTITLE_JSON_BYTES,
            )
            .await?
        };
        if status == StatusCode::UNAUTHORIZED {
            self.session_cache.invalidate("jwt").await;
            session = self.ensure_session().await?;
            rate_key =
                build_rate_limit_key(SubtitleProviderType::OpenSubtitles, &session.api_base_url);
            let dl_url = Url::parse(&format!(
                "{}/download",
                session.api_base_url.trim_end_matches('/')
            ))
            .map_err(|_| SubtitleProviderError::InvalidConfig("Invalid download URL".to_string()))?;
            let mut headers = self.base_headers()?;
            insert_bearer_auth(&mut headers, session.token.expose_secret())?;
            let retry = send_with_manual_redirects(
                &client,
                &self.resilience,
                &rate_key,
                self.capabilities().default_rps,
                Method::POST,
                dl_url,
                &headers,
                Some(&body),
                allow_loopback(&self.cfg),
                MAX_SUBTITLE_JSON_BYTES,
            )
            .await?;
            status = retry.0;
            resp_headers = retry.1;
            bytes = retry.2;
        }
        if status == StatusCode::NOT_ACCEPTABLE {
            let parsed = serde_json::from_slice::<DownloadResponse>(&bytes).ok();
            return Err(SubtitleProviderError::QuotaExhausted {
                reset_at: parsed.as_ref().and_then(|p| parse_reset_time_utc(p.reset_time_utc.as_deref())),
                remaining: parsed.and_then(|p| p.remaining).or(Some(0)),
            });
        }
        if !status.is_success() {
            return Err(map_common_error_status(status, &resp_headers, "OpenSubtitles"));
        }
        let meta: DownloadResponse = parse_json_body(&bytes, "OpenSubtitles")?;
        let reset_at = parse_reset_time_utc(meta.reset_time_utc.as_deref());
        let Some(link) = meta.link.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Err(SubtitleProviderError::QuotaExhausted {
                reset_at,
                remaining: meta.remaining.or(Some(0)),
            });
        };
        let file_url = validate_provider_url(link, allow_loopback(&self.cfg))?;
        let empty_headers = build_std_headers(&self.cfg.user_agent);
        let (fst, fheaders, fbytes) = send_with_manual_redirects(
            &client,
            &self.resilience,
            &format!("{rate_key}:cdn"),
            self.capabilities().default_rps,
            Method::GET,
            file_url,
            &empty_headers,
            None,
            allow_loopback(&self.cfg),
            MAX_SUBTITLE_DOWNLOAD_BYTES,
        )
        .await?;
        if !fst.is_success() {
            return Err(map_common_error_status(fst, &fheaders, "OpenSubtitles CDN"));
        }
        let fmt = meta
            .file_name
            .as_deref()
            .and_then(infer_subtitle_format_from_name)
            .unwrap_or(hit.format);
        Ok(DownloadedSubtitle {
            raw_bytes: fbytes,
            format: fmt,
            filename: meta.file_name,
            quota_remaining: meta.remaining,
            quota_reset_at: reset_at,
        })
    }
}
