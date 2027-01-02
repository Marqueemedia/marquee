//! Pluggable community subtitle provider framework, declarative capabilities, and factory.
//!
//! Owns the [`SubtitleProvider`] trait, [`SubtitleProviderCapabilities`], shared SSRF-safe
//! no-redirect download helpers, and [`build_subtitle_provider`]. Concrete targets live in
//! dedicated sibling modules (`opensubtitles`, `subdl`, `subsource`, `subvault`, `animetosho`,
//! `jimaku`), alongside bounded archive extraction (`unpack`) and `ffmpeg` VAD (`audio_vad`).
//! Invariants: strict `PublicOnlyDnsResolver` in prod, manual SSRF-checked redirects stripping
//! auth on origin change, 10 MiB download cap, zero `OnceLock` mutable globals, and URL secret
//! redaction on every error path.

pub mod animetosho;
pub mod audio_vad;
pub mod jimaku;
pub mod opensubtitles;
pub mod subdl;
pub mod subsource;
pub mod subvault;
pub mod unpack;

#[cfg(test)]
mod tests;

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, LOCATION};
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use url::Url;

use marquee_domain::enums::{HearingImpairedPolicy, MediaType, SubtitleFormat, SubtitleProviderType};
use marquee_domain::subtitles::subtitle_languages_match;

use crate::http::{
    HttpClientFactory, is_public_origin_url, read_limited_bytes, redact_secrets_in_text,
    redact_url_secrets, reject_cloud_metadata_url, same_url_origin, validate_redirect_target,
};
use crate::resilience::HttpResilience;

pub use self::animetosho::AnimeToshoProvider;
pub use self::audio_vad::{extract_audio_speech_spans, parse_silencedetect_to_speech_spans};
pub use self::jimaku::JimakuProvider;
pub use self::opensubtitles::OpenSubtitlesProvider;
pub use self::subdl::SubDlProvider;
pub use self::subsource::SubSourceProvider;
pub use self::subvault::SubvaultProvider;
pub use self::unpack::{
    MAX_ARCHIVE_ENTRIES, MAX_COMPRESSED_BYTES, MAX_UNCOMPRESSED_BYTES, MAX_XZ_DICT_MEMORY_KIB,
    extract_subtitle_payload, extract_subtitle_payload_async,
};

/// Strict maximum JSON metadata response size (4 MiB).
pub const MAX_SUBTITLE_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Strict maximum subtitle payload download size (10 MiB).
pub const MAX_SUBTITLE_DOWNLOAD_BYTES: usize = 10 * 1024 * 1024;
/// Maximum manual redirect hops followed during subtitle metadata or file fetches.
pub const MAX_SUBTITLE_REDIRECT_HOPS: usize = 3;
/// Per-request timeout for subtitle provider HTTP calls.
pub const SUBTITLE_HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// Declarative provider metadata and capability flags used by `marquee-core` orchestrators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubtitleProviderCapabilities {
    pub default_base_url: &'static str,
    pub requires_api_key: bool,
    pub supports_user_login: bool,
    pub supports_movies: bool,
    pub supports_tv: bool,
    pub supports_anime: bool,
    pub supports_moviehash: bool,
    pub supports_forced: bool,
    pub default_rps: u32,
    /// When `Some`, the provider serves only these canonical BCP-47 languages (e.g. Jimaku `["ja"]`).
    pub restricted_languages: Option<&'static [&'static str]>,
}

/// Returns declarative capabilities for `provider_type`.
pub const fn subtitle_provider_capabilities(
    provider_type: SubtitleProviderType,
) -> SubtitleProviderCapabilities {
    match provider_type {
        SubtitleProviderType::OpenSubtitles => SubtitleProviderCapabilities {
            default_base_url: "https://api.opensubtitles.com/api/v1",
            requires_api_key: true,
            supports_user_login: true,
            supports_movies: true,
            supports_tv: true,
            supports_anime: true,
            supports_moviehash: true,
            supports_forced: true,
            default_rps: 5,
            restricted_languages: None,
        },
        SubtitleProviderType::SubDl => SubtitleProviderCapabilities {
            default_base_url: "https://api.subdl.com/api/v1",
            requires_api_key: true,
            supports_user_login: false,
            supports_movies: true,
            supports_tv: true,
            supports_anime: true,
            supports_moviehash: false,
            supports_forced: false,
            default_rps: 3,
            restricted_languages: None,
        },
        SubtitleProviderType::SubSource => SubtitleProviderCapabilities {
            default_base_url: "https://api.subsource.net/api/v1",
            requires_api_key: true,
            supports_user_login: false,
            supports_movies: true,
            supports_tv: true,
            supports_anime: true,
            supports_moviehash: false,
            supports_forced: false,
            default_rps: 1,
            restricted_languages: None,
        },
        SubtitleProviderType::Subvault => SubtitleProviderCapabilities {
            default_base_url: "https://api.subvault.tv",
            requires_api_key: false,
            supports_user_login: false,
            supports_movies: false,
            supports_tv: true,
            supports_anime: false,
            supports_moviehash: false,
            supports_forced: false,
            default_rps: 2,
            restricted_languages: None,
        },
        SubtitleProviderType::AnimeTosho => SubtitleProviderCapabilities {
            default_base_url: "https://feed.animetosho.org/json",
            requires_api_key: false,
            supports_user_login: false,
            supports_movies: true,
            supports_tv: false,
            supports_anime: true,
            supports_moviehash: false,
            supports_forced: false,
            default_rps: 1,
            restricted_languages: None,
        },
        SubtitleProviderType::Jimaku => SubtitleProviderCapabilities {
            default_base_url: "https://jimaku.cc/api",
            requires_api_key: true,
            supports_user_login: false,
            supports_movies: true,
            supports_tv: false,
            supports_anime: true,
            supports_moviehash: false,
            supports_forced: false,
            default_rps: 1,
            restricted_languages: Some(&["ja"]),
        },
    }
}

/// Runtime configuration passed to [`build_subtitle_provider`].
#[derive(Clone)]
pub struct SubtitleProviderConfig {
    pub provider_type: SubtitleProviderType,
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    pub allow_insecure_tls: bool,
    pub explicit_proxy: Option<String>,
    pub user_agent: String,
    #[cfg(test)]
    pub allow_loopback_for_tests: bool,
}

impl std::fmt::Debug for SubtitleProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleProviderConfig")
            .field("provider_type", &self.provider_type)
            .field("base_url", &self.base_url)
            .field("has_api_key", &self.api_key.is_some())
            .field("has_username", &self.username.is_some())
            .field("has_password", &self.password.is_some())
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish_non_exhaustive()
    }
}

/// Query parameters for a community subtitle search.
#[derive(Debug, Clone)]
pub struct SubtitleSearchQuery {
    pub media_type: Option<MediaType>,
    pub title: String,
    pub year: Option<i32>,
    pub imdb_id: Option<String>,
    pub tmdb_id: Option<i64>,
    pub tvdb_id: Option<i64>,
    pub anidb_id: Option<i64>,
    pub anilist_id: Option<i64>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub file_name: Option<String>,
    pub moviehash: Option<String>,
    pub file_size_bytes: Option<u64>,
    pub languages: Vec<String>,
    pub forced: bool,
    pub hearing_impaired: HearingImpairedPolicy,
}

impl Default for SubtitleSearchQuery {
    fn default() -> Self {
        Self {
            media_type: None,
            title: String::new(),
            year: None,
            imdb_id: None,
            tmdb_id: None,
            tvdb_id: None,
            anidb_id: None,
            anilist_id: None,
            season: None,
            episode: None,
            file_name: None,
            moviehash: None,
            file_size_bytes: None,
            languages: Vec::new(),
            forced: false,
            hearing_impaired: HearingImpairedPolicy::Exclude,
        }
    }
}

/// Normalized subtitle search hit returned by any [`SubtitleProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSubtitleHit {
    pub provider_type: SubtitleProviderType,
    pub provider_sub_id: String,
    pub language: String,
    pub format: SubtitleFormat,
    pub release_name: String,
    pub forced: bool,
    pub hearing_impaired: bool,
    pub moviehash_match: bool,
    /// True only when the provider matched using an external ID or moviehash (not fuzzy text).
    pub matched_by_id: bool,
    /// Provider-verified season number, if strictly confirmed by the provider response/endpoint.
    pub season: Option<u32>,
    /// Provider-verified episode number, if strictly confirmed by the provider response/endpoint.
    pub episode: Option<u32>,
    /// Opaque provider download token (file ID, URL, or JSON token) passed back to `download()`.
    pub download_token: String,
    pub uploader: Option<String>,
    pub download_count: Option<u64>,
}

/// Downloaded raw subtitle payload plus updated provider quota telemetry.
#[derive(Debug, Clone)]
pub struct DownloadedSubtitle {
    pub raw_bytes: Vec<u8>,
    pub format: SubtitleFormat,
    pub filename: Option<String>,
    pub quota_remaining: Option<i32>,
    pub quota_reset_at: Option<DateTime<Utc>>,
}

/// Typed error contract allowing `marquee-core` to separate quota/rate backoffs from hard faults.
#[derive(Debug, thiserror::Error)]
pub enum SubtitleProviderError {
    #[error("subtitle provider authentication failed: {0}")]
    AuthFailed(String),
    #[error("subtitle provider quota exhausted (remaining={remaining:?}, reset_at={reset_at:?})")]
    QuotaExhausted {
        reset_at: Option<DateTime<Utc>>,
        remaining: Option<i32>,
    },
    #[error("subtitle provider rate limited (retry after {retry_after_secs}s)")]
    RateLimited { retry_after_secs: u64 },
    #[error("subtitle provider URL blocked by SSRF guard: {0}")]
    SsrfBlocked(String),
    #[error("subtitle provider configuration invalid: {0}")]
    InvalidConfig(String),
    #[error("subtitle provider upstream error: {0}")]
    Upstream(String),
    #[error("subtitle archive exceeded safety bounds: {0}")]
    ArchiveTooLarge(String),
    #[error("unsupported subtitle archive format: {0}")]
    UnsupportedArchive(String),
}

/// Pluggable contract implemented by every community subtitle provider adapter.
#[async_trait]
pub trait SubtitleProvider: Send + Sync {
    fn provider_type(&self) -> SubtitleProviderType;
    fn capabilities(&self) -> SubtitleProviderCapabilities;
    async fn test_connection(&self) -> Result<String, SubtitleProviderError>;
    async fn search(
        &self,
        query: &SubtitleSearchQuery,
    ) -> Result<Vec<ProviderSubtitleHit>, SubtitleProviderError>;
    async fn download(
        &self,
        hit: &ProviderSubtitleHit,
        target_season: Option<u32>,
        target_episode: Option<u32>,
    ) -> Result<DownloadedSubtitle, SubtitleProviderError>;
}

/// Instantiates the concrete [`SubtitleProvider`] for `cfg.provider_type`.
pub fn build_subtitle_provider(
    cfg: SubtitleProviderConfig,
    http_factory: HttpClientFactory,
    resilience: HttpResilience,
) -> Result<Box<dyn SubtitleProvider>, SubtitleProviderError> {
    match cfg.provider_type {
        SubtitleProviderType::OpenSubtitles => {
            Ok(Box::new(OpenSubtitlesProvider::new(cfg, http_factory, resilience)?))
        }
        SubtitleProviderType::SubDl => {
            Ok(Box::new(SubDlProvider::new(cfg, http_factory, resilience)?))
        }
        SubtitleProviderType::SubSource => {
            Ok(Box::new(SubSourceProvider::new(cfg, http_factory, resilience)?))
        }
        SubtitleProviderType::Subvault => {
            Ok(Box::new(SubvaultProvider::new(cfg, http_factory, resilience)?))
        }
        SubtitleProviderType::AnimeTosho => {
            Ok(Box::new(AnimeToshoProvider::new(cfg, http_factory, resilience)?))
        }
        SubtitleProviderType::Jimaku => {
            Ok(Box::new(JimakuProvider::new(cfg, http_factory, resilience)?))
        }
    }
}

pub(super) fn allow_loopback(cfg: &SubtitleProviderConfig) -> bool {
    #[cfg(test)]
    {
        cfg.allow_loopback_for_tests
    }
    #[cfg(not(test))]
    {
        let _ = cfg;
        false
    }
}

pub(super) fn validate_provider_url(
    raw: &str,
    allow_loopback_flag: bool,
) -> Result<Url, SubtitleProviderError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return Err(SubtitleProviderError::InvalidConfig(
            "Provider URL is empty, too long, or contains control characters".to_string(),
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        SubtitleProviderError::InvalidConfig("Invalid subtitle provider URL".to_string())
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SubtitleProviderError::InvalidConfig(
            "Subtitle provider URL must not contain embedded credentials".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(SubtitleProviderError::InvalidConfig(
            "Subtitle provider URL is missing a hostname".to_string(),
        ));
    }
    if allow_loopback_flag {
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(SubtitleProviderError::InvalidConfig(
                "Unsupported URL scheme".to_string(),
            ));
        }
        return Ok(parsed);
    }
    if parsed.scheme() != "https" {
        return Err(SubtitleProviderError::SsrfBlocked(
            "Subtitle providers require strict https:// URLs".to_string(),
        ));
    }
    reject_cloud_metadata_url(trimmed)
        .map_err(|e| SubtitleProviderError::SsrfBlocked(e.to_string()))?;
    if !is_public_origin_url(&parsed) {
        return Err(SubtitleProviderError::SsrfBlocked(
            "Subtitle providers must resolve to public internet origins".to_string(),
        ));
    }
    Ok(parsed)
}

/// Validates a client-supplied provider download URL against both SSRF checks and a strict
/// per-provider origin / HTTPS domain-suffix allowlist so arbitrary public URLs cannot be fetched.
pub(super) fn validate_provider_download_url(
    raw: &str,
    allowed_base_urls: &[&Url],
    allowed_host_suffixes: &[&str],
    allow_loopback_flag: bool,
) -> Result<Url, SubtitleProviderError> {
    let parsed = validate_provider_url(raw, allow_loopback_flag)?;
    let same_origin = allowed_base_urls
        .iter()
        .any(|base| same_url_origin(parsed.as_str(), base.as_str()));
    let allowed_domain = parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|host| {
            let lower = host.to_ascii_lowercase();
            allowed_host_suffixes.iter().any(|suffix| {
                let s = suffix.to_ascii_lowercase();
                lower == s || lower.ends_with(&format!(".{s}"))
            })
        });
    if !same_origin && !allowed_domain {
        return Err(SubtitleProviderError::SsrfBlocked(
            "Subtitle download URL does not match an allowed provider origin".to_string(),
        ));
    }
    Ok(parsed)
}

pub(super) async fn client_for_config(
    http_factory: &HttpClientFactory,
    cfg: &SubtitleProviderConfig,
) -> Result<Client, SubtitleProviderError> {
    let res = if allow_loopback(cfg) {
        http_factory
            .get_or_build_no_redirects(cfg.allow_insecure_tls, cfg.explicit_proxy.as_deref())
            .await
    } else {
        http_factory
            .get_or_build_public_only_no_redirects(
                cfg.allow_insecure_tls,
                cfg.explicit_proxy.as_deref(),
            )
            .await
    };
    res.map_err(|e| SubtitleProviderError::Upstream(redact_secrets_in_text(&e.to_string())))
}

pub(super) fn build_rate_limit_key(provider_type: SubtitleProviderType, base_url: &str) -> String {
    format!("subtitle:{}:{}", provider_type.as_str(), base_url.trim_end_matches('/'))
}

pub(super) fn query_wants_language(query: &SubtitleSearchQuery, target_lang: &str) -> bool {
    query
        .languages
        .iter()
        .any(|l| subtitle_languages_match(l, target_lang))
}

pub(super) fn strip_imdb_prefix(raw: &str) -> Option<String> {
    let digits = raw
        .trim()
        .strip_prefix("tt")
        .or_else(|| raw.trim().strip_prefix("TT"))
        .unwrap_or_else(|| raw.trim());
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        Some(digits.to_string())
    } else {
        None
    }
}

pub(super) fn ensure_tt_imdb(raw: &str) -> Option<String> {
    let digits = strip_imdb_prefix(raw)?;
    Some(format!("tt{digits}"))
}

pub(super) fn parse_reset_time_utc(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn header_is_auth_sensitive(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization" | "api-key" | "x-api-key" | "cookie" | "proxy-authorization"
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn send_with_manual_redirects(
    client: &Client,
    resilience: &HttpResilience,
    rate_key: &str,
    rps: u32,
    method: Method,
    initial_url: Url,
    headers: &HeaderMap,
    json_body: Option<&serde_json::Value>,
    allow_loopback_flag: bool,
    max_bytes: usize,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), SubtitleProviderError> {
    let mut current_url = initial_url.clone();
    let mut current_method = method;
    let mut send_auth_headers = true;
    let mut send_body = json_body.is_some();

    for hop in 0..=MAX_SUBTITLE_REDIRECT_HOPS {
        resilience.acquire_rate_limit(rate_key, rps.max(1)).await;

        let mut req: RequestBuilder = client
            .request(current_method.clone(), current_url.clone())
            .timeout(SUBTITLE_HTTP_TIMEOUT);
        for (name, val) in headers {
            if !send_auth_headers && header_is_auth_sensitive(name) {
                continue;
            }
            req = req.header(name, val);
        }
        if send_body
            && let Some(body) = json_body
        {
            req = req.json(body);
        }

        let resp = req.send().await.map_err(|e| {
            let clean = redact_secrets_in_text(&e.without_url().to_string());
            SubtitleProviderError::Upstream(format!(
                "request to {} failed: {clean}",
                redact_url_secrets(current_url.as_str())
            ))
        })?;
        let status = resp.status();
        let resp_headers = resp.headers().clone();

        if status.is_redirection() {
            if hop >= MAX_SUBTITLE_REDIRECT_HOPS {
                return Err(SubtitleProviderError::Upstream(
                    "Exceeded maximum redirect hops".to_string(),
                ));
            }
            let Some(loc) = resp_headers.get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(SubtitleProviderError::Upstream(
                    "Redirect response missing Location header".to_string(),
                ));
            };
            let next_url = if allow_loopback_flag {
                current_url.join(loc).map_err(|_| {
                    SubtitleProviderError::Upstream("Invalid redirect Location".to_string())
                })?
            } else {
                validate_redirect_target(&current_url, loc, true)
                    .await
                    .map_err(|e| SubtitleProviderError::SsrfBlocked(e.to_string()))?
            };
            if !allow_loopback_flag && next_url.scheme() != "https" {
                return Err(SubtitleProviderError::SsrfBlocked(
                    "Refusing HTTPS to HTTP downgrade redirect".to_string(),
                ));
            }
            if !same_url_origin(current_url.as_str(), next_url.as_str()) {
                send_auth_headers = false;
            }
            if matches!(
                status,
                StatusCode::SEE_OTHER | StatusCode::FOUND | StatusCode::MOVED_PERMANENTLY
            ) {
                current_method = Method::GET;
                send_body = false;
            }
            current_url = next_url;
            continue;
        }

        let bytes = read_limited_bytes(resp, max_bytes).await.map_err(|e| {
            SubtitleProviderError::Upstream(redact_secrets_in_text(&e.to_string()))
        })?;
        return Ok((status, resp_headers, bytes));
    }

    Err(SubtitleProviderError::Upstream(
        "Redirect loop exceeded".to_string(),
    ))
}

pub(super) fn parse_retry_after_secs(headers: &HeaderMap, fallback: u64) -> u64 {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|s| s.clamp(1, 3600))
        .unwrap_or(fallback)
}

pub(super) fn parse_json_body<T: DeserializeOwned>(
    bytes: &[u8],
    provider_label: &str,
) -> Result<T, SubtitleProviderError> {
    serde_json::from_slice(bytes).map_err(|e| {
        SubtitleProviderError::Upstream(format!("{provider_label} invalid JSON response: {e}"))
    })
}

pub(super) fn map_common_error_status(
    status: StatusCode,
    headers: &HeaderMap,
    provider_label: &str,
) -> SubtitleProviderError {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            SubtitleProviderError::AuthFailed(format!("{provider_label} returned HTTP {status}"))
        }
        StatusCode::TOO_MANY_REQUESTS => SubtitleProviderError::RateLimited {
            retry_after_secs: parse_retry_after_secs(headers, 15),
        },
        other => SubtitleProviderError::Upstream(format!("{provider_label} returned HTTP {other}")),
    }
}

pub(super) fn build_std_headers(user_agent: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Ok(ua) = HeaderValue::from_str(user_agent.trim()) {
        headers.insert(reqwest::header::USER_AGENT, ua);
    }
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("application/json"),
    );
    headers
}

pub(super) fn insert_header_secret(
    headers: &mut HeaderMap,
    name: &'static str,
    value: &str,
) -> Result<(), SubtitleProviderError> {
    let hn = HeaderName::from_static(name);
    let hv = HeaderValue::from_str(value.trim()).map_err(|_| {
        SubtitleProviderError::InvalidConfig(format!("Invalid characters in {name} header"))
    })?;
    headers.insert(hn, hv);
    Ok(())
}

pub(super) fn insert_bearer_auth(
    headers: &mut HeaderMap,
    token: &str,
) -> Result<(), SubtitleProviderError> {
    let hv = HeaderValue::from_str(&format!("Bearer {}", token.trim())).map_err(|_| {
        SubtitleProviderError::InvalidConfig("Invalid characters in Bearer token".to_string())
    })?;
    headers.insert(AUTHORIZATION, hv);
    Ok(())
}

pub(super) fn infer_subtitle_format_from_name(name: &str) -> Option<SubtitleFormat> {
    let lower = name.trim().to_ascii_lowercase();
    let base = lower
        .strip_suffix(".xz")
        .or_else(|| lower.strip_suffix(".zip"))
        .unwrap_or(&lower);
    if base.ends_with(".srt") {
        Some(SubtitleFormat::Srt)
    } else if base.ends_with(".ass") || base.ends_with(".ssa") {
        Some(SubtitleFormat::Ass)
    } else if base.ends_with(".vtt") {
        Some(SubtitleFormat::Vtt)
    } else if base.ends_with(".sub") || base.ends_with(".idx") {
        Some(SubtitleFormat::Vobsub)
    } else {
        None
    }
}
