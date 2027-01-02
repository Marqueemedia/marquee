//! Pluggable streaming activity monitor target framework (Tracearr and Tautulli).
//!
//! Owns the [`ActivityMonitorClient`] trait, declarative [`ActivityMonitorCapabilities`] +
//! [`activity_monitor_capabilities`], normalized session/history/stats/user/violation DTOs, shared
//! URL/artwork/error-redaction helpers, and the [`build_activity_monitor_client`] factory.
//! Concrete targets live in dedicated modules (`tracearr.rs`, `tautulli.rs`).
//! Does *not* own DB persistence, AEAD secret encryption, or RBAC (`marquee-core`).
//! Invariants: 100% `rustls` with no redirects; zero `OnceLock` globals; API tokens redacted from
//! `Debug` and error text; stream termination is never auto-retried; artwork proxy blocks SSRF.

pub mod tautulli;
pub mod tracearr;

use std::fmt;

use anyhow::{Result, bail};
use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::Url;
use utoipa::ToSchema;

use marquee_domain::ActivityMonitorType;

use crate::http::{
    HttpClientFactory, redact_secrets_in_text, redact_url_secrets, reject_cloud_metadata_url,
    same_url_origin, validate_base_url,
};
use crate::resilience::HttpResilience;

pub use tautulli::TautulliMonitorClient;
pub use tracearr::TracearrMonitorClient;

pub const MAX_MONITOR_JSON_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_MONITOR_ARTWORK_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_STREAM_ID_LEN: usize = 256;
pub const MAX_ARTWORK_PATH_LEN: usize = 1024;
pub const MONITOR_RATE_LIMIT_RPS: u32 = 10;

/// Typed error returned by [`ActivityMonitorClient::fetch_artwork`] so core services can map
/// invalid paths to `400`, missing upstream artwork to `404`, and other upstream failures to a
/// generic `502` without leaking upstream status/MIME details.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActivityMonitorArtworkError {
    #[error("Invalid artwork path: {0}")]
    InvalidPath(String),
    #[error("Artwork not found")]
    NotFound,
    #[error("Upstream artwork error: {0}")]
    Upstream(String),
}

/// Declarative per-provider capabilities so core services and UI branch on flags instead of
/// concrete provider variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActivityMonitorCapabilities {
    pub supports_terminate_stream: bool,
    pub supports_violations: bool,
    pub supports_trust_scores: bool,
    pub supports_multi_server: bool,
    pub supports_activity_trends: bool,
    pub supports_top_media: bool,
    pub supports_artwork_proxy: bool,
    pub default_port: u16,
}

/// Returns the static declarative capabilities for `monitor_type`.
pub const fn activity_monitor_capabilities(
    monitor_type: ActivityMonitorType,
) -> ActivityMonitorCapabilities {
    match monitor_type {
        ActivityMonitorType::Tracearr => ActivityMonitorCapabilities {
            supports_terminate_stream: true,
            supports_violations: true,
            supports_trust_scores: true,
            supports_multi_server: true,
            supports_activity_trends: true,
            supports_top_media: true,
            supports_artwork_proxy: true,
            default_port: 3000,
        },
        ActivityMonitorType::Tautulli => ActivityMonitorCapabilities {
            supports_terminate_stream: true,
            supports_violations: false,
            supports_trust_scores: false,
            supports_multi_server: false,
            supports_activity_trends: true,
            supports_top_media: true,
            supports_artwork_proxy: true,
            default_port: 8181,
        },
    }
}

/// Decrypted connection configuration handed to [`build_activity_monitor_client`].
#[derive(Clone)]
pub struct MonitorConnectionInfo {
    pub monitor_type: ActivityMonitorType,
    pub base_url: String,
    pub api_token: SecretString,
    pub allow_insecure_tls: bool,
}

impl fmt::Debug for MonitorConnectionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MonitorConnectionInfo")
            .field("monitor_type", &self.monitor_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &"[REDACTED]")
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorServerSummary {
    pub id: String,
    pub name: String,
    pub server_type: String,
    pub online: bool,
    pub active_streams: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorConnectionTestResult {
    pub server_name: String,
    pub server_version: String,
    pub servers: Vec<MonitorServerSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct ActiveStreamItem {
    pub stream_id: String,
    pub server_id: Option<String>,
    pub server_name: Option<String>,
    pub username: String,
    pub user_avatar_path: Option<String>,
    pub title: String,
    pub full_title: String,
    pub media_type: String,
    pub show_title: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub year: Option<i32>,
    pub thumb_path: Option<String>,
    pub state: String,
    pub progress_percent: u8,
    pub progress_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub started_at: Option<String>,
    pub is_transcode: bool,
    pub transcode_decision: String,
    pub video_decision: Option<String>,
    pub audio_decision: Option<String>,
    pub bitrate_kbps: Option<u64>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<i32>,
    pub stream_video_codec: Option<String>,
    pub stream_audio_codec: Option<String>,
    pub player: Option<String>,
    pub platform: Option<String>,
    pub device: Option<String>,
    pub product: Option<String>,
    pub ip_address: Option<String>,
    pub location: Option<String>,
    pub is_local: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct StreamsSummary {
    pub total: u32,
    pub direct_play: u32,
    pub direct_stream: u32,
    pub transcode: u32,
    pub total_bandwidth_kbps: u64,
    pub lan_bandwidth_kbps: u64,
    pub wan_bandwidth_kbps: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct StreamsSnapshot {
    pub summary: StreamsSummary,
    pub streams: Vec<ActiveStreamItem>,
    pub servers: Vec<MonitorServerSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TerminateStreamRequest {
    pub stream_id: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TerminateStreamResult {
    pub success: bool,
    pub message: Option<String>,
    pub termination_log_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct HistoryQuery {
    pub page: u32,
    pub page_size: u32,
    pub media_type: Option<String>,
    pub user: Option<String>,
    pub search: Option<String>,
    pub server_id: Option<String>,
    pub transcode_decision: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct HistoryItem {
    pub id: String,
    pub server_id: Option<String>,
    pub server_name: Option<String>,
    pub username: String,
    pub user_avatar_path: Option<String>,
    pub title: String,
    pub full_title: String,
    pub media_type: String,
    pub show_title: Option<String>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub year: Option<i32>,
    pub thumb_path: Option<String>,
    pub started_at: Option<String>,
    pub stopped_at: Option<String>,
    pub duration_secs: u64,
    pub watched: bool,
    pub progress_percent: Option<u8>,
    pub is_transcode: bool,
    pub transcode_decision: String,
    pub video_decision: Option<String>,
    pub audio_decision: Option<String>,
    pub bitrate_kbps: Option<u64>,
    pub resolution: Option<String>,
    pub player: Option<String>,
    pub platform: Option<String>,
    pub device: Option<String>,
    pub ip_address: Option<String>,
    pub location: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ActivityTrendPoint {
    pub date: String,
    pub plays: u64,
    pub direct_play: u64,
    pub direct_stream: u64,
    pub transcode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TopMediaItem {
    pub title: String,
    pub media_type: String,
    pub year: Option<i32>,
    pub plays: u64,
    pub duration_secs: u64,
    pub unique_users: Option<u64>,
    pub thumb_path: Option<String>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct TopUserItem {
    pub username: String,
    pub display_name: Option<String>,
    pub plays: u64,
    pub duration_secs: u64,
    pub avatar_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq)]
pub struct ActivityStatsSnapshot {
    pub days: u32,
    pub active_streams: u32,
    pub total_users: u64,
    pub total_sessions: u64,
    pub today_plays: Option<u64>,
    pub watch_time_hours: Option<f64>,
    pub recent_violations: Option<u64>,
    pub direct_play_count: u64,
    pub direct_stream_count: u64,
    pub transcode_count: u64,
    pub trends: Vec<ActivityTrendPoint>,
    pub top_movies: Vec<TopMediaItem>,
    pub top_shows: Vec<TopMediaItem>,
    pub top_users: Vec<TopUserItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MonitorUserQuery {
    pub page: u32,
    pub page_size: u32,
    pub search: Option<String>,
    pub server_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorUserItem {
    pub id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_path: Option<String>,
    pub role: Option<String>,
    pub trust_score: Option<i32>,
    pub total_violations: Option<u64>,
    pub total_plays: u64,
    pub total_duration_secs: Option<u64>,
    pub last_seen_at: Option<String>,
    pub server_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorUserPage {
    pub items: Vec<MonitorUserItem>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MonitorViolationQuery {
    pub page: u32,
    pub page_size: u32,
    pub server_id: Option<String>,
    pub severity: Option<String>,
    pub acknowledged: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorViolationItem {
    pub id: String,
    pub server_id: Option<String>,
    pub server_name: Option<String>,
    pub severity: String,
    pub acknowledged: bool,
    pub rule_name: String,
    pub rule_type: Option<String>,
    pub username: Option<String>,
    pub user_avatar_path: Option<String>,
    pub created_at: String,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct MonitorViolationPage {
    pub supported: bool,
    pub items: Vec<MonitorViolationItem>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

#[derive(Debug, Clone)]
pub struct MonitorArtworkPayload {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// Pluggable contract for Tracearr and Tautulli streaming activity monitor targets.
#[async_trait]
pub trait ActivityMonitorClient: Send + Sync {
    async fn test_connection(&self) -> Result<MonitorConnectionTestResult>;
    async fn get_streams(&self, server_id: Option<&str>) -> Result<StreamsSnapshot>;
    async fn terminate_stream(&self, req: &TerminateStreamRequest) -> Result<TerminateStreamResult>;
    async fn get_history(&self, query: &HistoryQuery) -> Result<HistoryPage>;
    async fn get_stats(&self, days: u32, server_id: Option<&str>) -> Result<ActivityStatsSnapshot>;
    async fn get_users(&self, query: &MonitorUserQuery) -> Result<MonitorUserPage>;
    async fn get_violations(&self, query: &MonitorViolationQuery) -> Result<MonitorViolationPage>;
    async fn fetch_artwork(&self, path: &str) -> Result<MonitorArtworkPayload>;
}

/// Constructs the concrete [`ActivityMonitorClient`] for `conn.monitor_type`.
pub fn build_activity_monitor_client(
    http: HttpClientFactory,
    resilience: HttpResilience,
    conn: MonitorConnectionInfo,
) -> Result<Box<dyn ActivityMonitorClient>> {
    match conn.monitor_type {
        ActivityMonitorType::Tracearr => {
            Ok(Box::new(TracearrMonitorClient::new(http, resilience, conn)?))
        }
        ActivityMonitorType::Tautulli => {
            Ok(Box::new(TautulliMonitorClient::new(http, resilience, conn)?))
        }
    }
}

pub(crate) fn normalize_monitor_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Monitor base URL must not be empty");
    }
    let normalized = validate_base_url(trimmed, trimmed)?;
    reject_cloud_metadata_url(&normalized)?;
    Ok(normalized.trim_end_matches('/').to_string())
}

pub(crate) fn monitor_origin_key(prefix: &str, base_url: &str) -> String {
    let origin = Url::parse(base_url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "unknown".to_string());
    format!("{prefix}:{origin}")
}

/// Rejects stream IDs that contain path separators, query/fragment delimiters, traversal segments,
/// or control characters before interpolation into upstream REST routes.
pub fn validate_stream_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_STREAM_ID_LEN {
        bail!("Invalid stream_id length");
    }
    if trimmed.contains("..")
        || trimmed.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | '?' | '#' | '%' | '\0')
        })
    {
        bail!("Invalid characters in stream_id");
    }
    Ok(trimmed.to_string())
}

/// Validates a relative artwork path so artwork proxying can never target arbitrary hosts or
/// escape the monitor's origin/subpath via `//`, schemes, backslashes, fragments, percent-encoded
/// separators, or `.` / `..` segments.
pub fn validate_relative_artwork_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ARTWORK_PATH_LEN {
        bail!("Invalid artwork path");
    }
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        bail!("Artwork path must be a single-slash relative path");
    }
    if trimmed.contains('\\') || trimmed.contains('#') || trimmed.chars().any(|c| c.is_control()) {
        bail!("Invalid characters in artwork path");
    }
    let without_query = trimmed.split_once('?').map_or(trimmed, |(p, _)| p);
    let path_only = without_query
        .split_once('#')
        .map_or(without_query, |(p, _)| p);
    let lower_path = path_only.to_ascii_lowercase();
    if lower_path.contains("%2e")
        || lower_path.contains("%2f")
        || lower_path.contains("%5c")
        || lower_path.contains("%00")
        || lower_path.contains("%25")
    {
        bail!("Artwork path must not contain encoded traversal or separator characters");
    }
    if path_only.split('/').any(|seg| seg == "." || seg == "..") {
        bail!("Artwork path must not contain traversal segments");
    }
    Ok(trimmed.to_string())
}

pub(crate) fn build_same_origin_artwork_url(base_url: &str, rel_path: &str) -> Result<String> {
    let valid_path = validate_relative_artwork_path(rel_path)?;
    let full = format!("{}{}", base_url.trim_end_matches('/'), valid_path);
    if !same_url_origin(base_url, &full) {
        bail!("Artwork URL escaped monitor origin");
    }
    let base = Url::parse(base_url).map_err(|_| anyhow::anyhow!("Invalid monitor base URL"))?;
    let joined = Url::parse(&full).map_err(|_| anyhow::anyhow!("Invalid artwork URL"))?;
    let base_prefix = base.path().trim_end_matches('/');
    if !base_prefix.is_empty() {
        let joined_path = joined.path();
        if joined_path != base_prefix && !joined_path.starts_with(&format!("{base_prefix}/")) {
            bail!("Artwork URL escaped monitor subpath");
        }
    }
    Ok(full)
}

pub(crate) fn ensure_raster_image_content_type(headers: &reqwest::header::HeaderMap) -> Result<String> {
    let raw = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        mime.as_str(),
        "image/jpeg" | "image/jpg" | "image/png" | "image/webp" | "image/gif" | "image/avif"
    ) {
        bail!("Upstream artwork did not return a raster image content type");
    }
    Ok(mime)
}

pub(crate) fn scrub_monitor_error(raw: &str, secret: &str) -> String {
    let s = secret.trim();
    let without_tok = if !s.is_empty() {
        raw.replace(s, "[REDACTED]")
    } else {
        raw.to_string()
    };
    // `redact_secrets_in_text` runs `redact_urls_in_text` internally; do NOT pass free-form text
    // to `redact_url_secrets` (which collapses non-URLs to `[unparseable URL redacted]`).
    redact_secrets_in_text(&without_tok)
}

pub(crate) fn format_episode_full_title(
    show_title: Option<&str>,
    season: Option<i32>,
    episode: Option<i32>,
    title: &str,
) -> String {
    match (show_title.filter(|s| !s.trim().is_empty()), season, episode) {
        (Some(show), Some(s), Some(e)) => format!("{show} - S{s:02}E{e:02} - {title}"),
        (Some(show), _, _) if !title.is_empty() => format!("{show} - {title}"),
        (Some(show), _, _) => show.to_string(),
        _ => title.to_string(),
    }
}

pub(crate) fn normalize_transcode_decision(
    is_transcode: bool,
    video_decision: Option<&str>,
    audio_decision: Option<&str>,
) -> String {
    let vd = video_decision.unwrap_or("").trim().to_ascii_lowercase();
    let ad = audio_decision.unwrap_or("").trim().to_ascii_lowercase();
    if is_transcode || vd == "transcode" || ad == "transcode" {
        "transcode".to_string()
    } else if vd == "copy" || vd == "direct stream" || vd == "directstream" || ad == "copy" {
        "direct_stream".to_string()
    } else {
        "direct_play".to_string()
    }
}

pub(crate) fn compute_progress_percent(progress_ms: Option<u64>, duration_ms: Option<u64>) -> u8 {
    match (progress_ms, duration_ms) {
        (Some(p), Some(d)) if d > 0 => ((p.saturating_mul(100)) / d).min(100) as u8,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue};

    #[test]
    fn artwork_path_blocks_traversal_encoded_separators_and_fragments() {
        assert!(validate_relative_artwork_path("/..?x=1").is_err());
        assert!(validate_relative_artwork_path("/sub/..?x=1").is_err());
        assert!(validate_relative_artwork_path("/./poster.jpg").is_err());
        assert!(validate_relative_artwork_path("/%2e%2e/secret").is_err());
        assert!(validate_relative_artwork_path("/%2E%2E/secret").is_err());
        assert!(validate_relative_artwork_path("/a/%2f/b").is_err());
        assert!(validate_relative_artwork_path("/a/%5c/b").is_err());
        assert!(validate_relative_artwork_path("/a/b#frag").is_err());
        assert!(validate_relative_artwork_path("/api/poster/1?size=250").is_ok());
    }

    #[test]
    fn same_origin_artwork_url_enforces_subpath_prefix() {
        assert!(
            build_same_origin_artwork_url("https://proxy.lan/tracearr", "/..?x=1").is_err()
        );
        assert!(
            build_same_origin_artwork_url("https://proxy.lan/tracearr", "/%2e%2e/other/img.png")
                .is_err()
        );
        assert_eq!(
            build_same_origin_artwork_url(
                "https://proxy.lan/tracearr",
                "/api/poster/1?size=250"
            )
            .unwrap(),
            "https://proxy.lan/tracearr/api/poster/1?size=250"
        );
    }

    #[test]
    fn raster_mime_allowlist_rejects_svg_variants_and_html() {
        for bad in [
            "image/svg+xml",
            "image/svg",
            "image/x-svg+xml",
            "text/html",
            "application/octet-stream",
        ] {
            let mut h = HeaderMap::new();
            h.insert(CONTENT_TYPE, HeaderValue::from_static(bad));
            assert!(
                ensure_raster_image_content_type(&h).is_err(),
                "expected {bad} to be rejected"
            );
        }
        for good in [
            "image/jpeg",
            "image/jpeg; charset=utf-8",
            "image/jpg",
            "image/png",
            "image/webp",
            "image/gif",
            "image/avif",
        ] {
            let mut h = HeaderMap::new();
            h.insert(CONTENT_TYPE, HeaderValue::from_static(good));
            assert!(
                ensure_raster_image_content_type(&h).is_ok(),
                "expected {good} to be allowed"
            );
        }
    }
}
