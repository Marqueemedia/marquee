//! Tracearr streaming activity monitor adapter (Public REST API v1 + best-effort v2).
//!
//! Owns [`TracearrMonitorClient`] implementing [`ActivityMonitorClient`] against Tracearr's
//! `Authorization: Bearer <token>` public endpoints (`/api/v1/public/{health,streams,history,stats,
//! activity,users,violations}` and `POST /api/v1/public/streams/{id}/terminate`), plus optional
//! `/api/v2/public/top-media` with graceful degradation when absent on older Tracearr builds.
//! Does *not* own DB persistence (`marquee-core`) or Tautulli RPC (`tautulli.rs`).
//! Invariants: never auto-retries stream termination; normalizes bitrate to kbps; blocks SSRF and
//! path traversal on artwork proxy and stream IDs; redacts API tokens in all error paths.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::http::{HttpClientFactory, read_limited_bytes, read_limited_json};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

use super::{
    ActiveStreamItem, ActivityMonitorArtworkError, ActivityMonitorClient, ActivityStatsSnapshot,
    ActivityTrendPoint, HistoryItem, HistoryPage, HistoryQuery, MAX_MONITOR_ARTWORK_BYTES,
    MAX_MONITOR_JSON_BYTES, MONITOR_RATE_LIMIT_RPS, MonitorArtworkPayload, MonitorConnectionInfo,
    MonitorConnectionTestResult, MonitorServerSummary, MonitorUserItem, MonitorUserPage,
    MonitorUserQuery, MonitorViolationItem, MonitorViolationPage, MonitorViolationQuery,
    StreamsSnapshot, StreamsSummary, TerminateStreamRequest, TerminateStreamResult, TopMediaItem,
    TopUserItem, build_same_origin_artwork_url, compute_progress_percent,
    ensure_raster_image_content_type, format_episode_full_title, monitor_origin_key,
    normalize_monitor_base_url, normalize_transcode_decision, scrub_monitor_error,
    validate_stream_id,
};

const MAX_FILTER_SCAN_PAGES: u32 = 5;
const MAX_TERMINATE_ERROR_BYTES: usize = 4096;

#[derive(Clone)]
pub struct TracearrMonitorClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_token: SecretString,
    allow_insecure_tls: bool,
    breaker_key: String,
}

impl TracearrMonitorClient {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        conn: MonitorConnectionInfo,
    ) -> Result<Self> {
        let base_url = normalize_monitor_base_url(&conn.base_url)?;
        if conn.api_token.expose_secret().trim().is_empty() {
            bail!("Tracearr API token must not be empty");
        }
        let breaker_key = monitor_origin_key("tracearr", &base_url);
        Ok(Self {
            http,
            resilience,
            base_url,
            api_token: conn.api_token,
            allow_insecure_tls: conn.allow_insecure_tls,
            breaker_key,
        })
    }

    fn auth_header(&self) -> Result<HeaderValue> {
        let raw = format!("Bearer {}", self.api_token.expose_secret().trim());
        HeaderValue::from_str(&raw).context("Invalid Tracearr API token header value")
    }

    fn scrub(&self, msg: &str) -> String {
        scrub_monitor_error(msg, self.api_token.expose_secret())
    }

    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;
        let url = format!("{}{}", self.base_url, path);
        let auth = self.auth_header()?;
        let res = self
            .resilience
            .send_with_retry(&self.breaker_key, || {
                client
                    .get(&url)
                    .header(AUTHORIZATION, auth.clone())
                    .query(query)
            })
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&e.to_string())))?;

        let status = res.status();
        if !status.is_success() {
            let headers = res.headers().clone();
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                &headers,
                format!("Tracearr {path} returned HTTP {status}"),
            );
            return Err(anyhow::anyhow!("{}", self.scrub(&err.to_string())));
        }

        read_limited_json::<T>(res, MAX_MONITOR_JSON_BYTES)
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "Invalid Tracearr response for {path}: {}",
                    self.scrub(&format!("{e:#}"))
                )
            })
    }
}

/// Tracearr reports bitrate in kbps normally, though some upstream servers emit raw bps (> 1M).
fn normalize_bitrate_kbps(raw: Option<u64>) -> Option<u64> {
    raw.map(|v| if v > 1_000_000 { v / 1000 } else { v })
}

/// Parses Tracearr `StreamsSummary.totalBitrate` into kbps. Tracearr OpenAPI v1 emits formatted
/// strings like `"45.2 Mbps"`, while older/custom payloads may emit integers (kbps or raw bps) or null.
fn parse_bitrate_kbps_str(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num_part, multiplier) = if let Some(s) = lower.strip_suffix("gbps") {
        (s.trim(), 1_000_000.0)
    } else if let Some(s) = lower.strip_suffix("mbps") {
        (s.trim(), 1_000.0)
    } else if let Some(s) = lower.strip_suffix("kbps") {
        (s.trim(), 1.0)
    } else if let Some(s) = lower.strip_suffix("bps") {
        (s.trim(), 0.001)
    } else {
        // Plain numeric string: match normalize_bitrate_kbps heuristic.
        return trimmed
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|v| {
                let n = v.round() as u64;
                normalize_bitrate_kbps(Some(n)).unwrap_or(0)
            })
            .unwrap_or(0);
    };
    num_part
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| (v * multiplier).round() as u64)
        .unwrap_or(0)
}

fn de_null_default<'de, D, T>(de: D) -> std::result::Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}

fn value_to_opt_u64(val: Value) -> Option<u64> {
    match val {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                Some(u)
            } else if let Some(i) = n.as_i64() {
                Some(i.max(0) as u64)
            } else {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.max(0.0).round() as u64)
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(u) = trimmed.parse::<u64>() {
                Some(u)
            } else if let Ok(i) = trimmed.parse::<i64>() {
                Some(i.max(0) as u64)
            } else {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f.max(0.0).round() as u64)
            }
        }
        _ => None,
    }
}

fn de_opt_u64_lenient<'de, D>(de: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?.and_then(value_to_opt_u64))
}

fn de_u64_lenient<'de, D>(de: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?
        .and_then(value_to_opt_u64)
        .unwrap_or(0))
}

fn de_u32_lenient<'de, D>(de: D) -> std::result::Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?
        .and_then(value_to_opt_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0))
}

fn de_opt_u32_lenient<'de, D>(de: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?
        .and_then(value_to_opt_u64)
        .and_then(|v| u32::try_from(v).ok()))
}

fn de_opt_i32_lenient<'de, D>(de: D) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(val) = Option::<Value>::deserialize(de)? else {
        return Ok(None);
    };
    Ok(match val {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i32::try_from(i).ok()
            } else {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.round() as i64)
                    .and_then(|i| i32::try_from(i).ok())
            }
        }
        Value::String(s) => {
            let t = s.trim();
            t.parse::<i32>().ok().or_else(|| {
                t.parse::<f64>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f.round() as i64)
                    .and_then(|i| i32::try_from(i).ok())
            })
        }
        _ => None,
    })
}

fn value_to_opt_f64(val: Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn de_f64_lenient<'de, D>(de: D) -> std::result::Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?
        .and_then(value_to_opt_f64)
        .unwrap_or(0.0))
}

fn de_opt_f64_lenient<'de, D>(de: D) -> std::result::Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?.and_then(value_to_opt_f64))
}

fn de_opt_bool_lenient<'de, D>(de: D) -> std::result::Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(val) = Option::<Value>::deserialize(de)? else {
        return Ok(None);
    };
    Ok(match val {
        Value::Bool(b) => Some(b),
        Value::Number(n) => n.as_i64().map(|i| i != 0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

fn value_to_opt_string(val: Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn de_string_or_num_default<'de, D>(de: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?
        .and_then(value_to_opt_string)
        .unwrap_or_default())
}

fn de_opt_string_or_num<'de, D>(de: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<Value>::deserialize(de)?.and_then(value_to_opt_string))
}

fn de_opt_bitrate_kbps<'de, D>(de: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(val) = Option::<Value>::deserialize(de)? else {
        return Ok(None);
    };
    Ok(match val {
        Value::Null => None,
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                normalize_bitrate_kbps(Some(u))
            } else if let Some(i) = n.as_i64() {
                normalize_bitrate_kbps(Some(i.max(0) as u64))
            } else {
                n.as_f64()
                    .filter(|f| f.is_finite() && *f >= 0.0)
                    .and_then(|f| normalize_bitrate_kbps(Some(f.round() as u64)))
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| parse_bitrate_kbps_str(trimmed))
        }
        _ => None,
    })
}

fn de_tracearr_bitrate_kbps<'de, D>(de: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(de_opt_bitrate_kbps(de)?.unwrap_or(0))
}

fn de_opt_history_user<'de, D>(de: D) -> std::result::Result<Option<RawHistoryUser>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(val) = Option::<Value>::deserialize(de)? else {
        return Ok(None);
    };
    Ok(match val {
        Value::Object(_) => serde_json::from_value::<RawHistoryUser>(val).ok(),
        Value::String(s) => Some(RawHistoryUser {
            username: Some(s),
            display_name: None,
            avatar_url: None,
            thumb_url: None,
        }),
        _ => None,
    })
}

/// Tracearr OpenAPI v1 `/api/v1/public/activity` accepts strictly `week | month | year`.
fn period_for_days(days: u32) -> &'static str {
    if days <= 7 {
        "week"
    } else if days <= 31 {
        "month"
    } else {
        "year"
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHealth {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    servers: Vec<RawHealthServer>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHealthServer {
    id: String,
    name: String,
    #[serde(default, rename = "type")]
    server_type: String,
    #[serde(default)]
    online: bool,
    #[serde(default)]
    active_streams: u32,
}

#[derive(Debug, Deserialize)]
struct RawStreamsResponse {
    #[serde(default, deserialize_with = "de_null_default")]
    data: Vec<RawStream>,
    #[serde(default)]
    summary: Option<RawStreamsSummary>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStreamsSummary {
    #[serde(default, deserialize_with = "de_u32_lenient")]
    total: u32,
    #[serde(default, deserialize_with = "de_u32_lenient")]
    transcodes: u32,
    #[serde(default, deserialize_with = "de_u32_lenient")]
    direct_streams: u32,
    #[serde(default, deserialize_with = "de_u32_lenient")]
    direct_plays: u32,
    #[serde(default, deserialize_with = "de_tracearr_bitrate_kbps")]
    total_bitrate: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStream {
    #[serde(default, deserialize_with = "de_string_or_num_default")]
    id: String,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    server_id: Option<String>,
    #[serde(default)]
    server_name: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    user_avatar_url: Option<String>,
    #[serde(default)]
    user_thumb: Option<String>,
    #[serde(default)]
    media_title: Option<String>,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    show_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    season_number: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    episode_number: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    year: Option<i32>,
    #[serde(default)]
    poster_url: Option<String>,
    #[serde(default)]
    thumb_path: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64_lenient")]
    duration_ms: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_lenient")]
    progress_ms: Option<u64>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_lenient")]
    is_transcode: Option<bool>,
    #[serde(default)]
    video_decision: Option<String>,
    #[serde(default)]
    audio_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bitrate_kbps")]
    bitrate: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    resolution: Option<String>,
    #[serde(default)]
    source_video_codec_display: Option<String>,
    #[serde(default)]
    source_video_codec: Option<String>,
    #[serde(default)]
    source_audio_codec_display: Option<String>,
    #[serde(default)]
    source_audio_codec: Option<String>,
    #[serde(default)]
    source_audio_channels: Option<i32>,
    #[serde(default)]
    stream_video_codec_display: Option<String>,
    #[serde(default)]
    stream_video_codec: Option<String>,
    #[serde(default)]
    stream_audio_codec_display: Option<String>,
    #[serde(default)]
    stream_audio_codec: Option<String>,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    player: Option<String>,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    platform: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTerminateResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    termination_log_id: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMeta {
    #[serde(
        default,
        alias = "totalCount",
        alias = "total_count",
        alias = "count",
        deserialize_with = "de_u64_lenient"
    )]
    total: u64,
    #[serde(default, deserialize_with = "de_u32_lenient")]
    page: u32,
    #[serde(
        default,
        rename = "pageSize",
        alias = "page_size",
        alias = "limit",
        deserialize_with = "de_u32_lenient"
    )]
    page_size: u32,
    #[serde(
        default,
        rename = "totalPages",
        alias = "total_pages",
        deserialize_with = "de_opt_u32_lenient"
    )]
    total_pages: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawHistoryPayload {
    Wrapped(RawHistoryResponse),
    Bare(Vec<RawHistoryItem>),
}

impl RawHistoryPayload {
    fn into_parts(self) -> (Vec<RawHistoryItem>, Option<RawMeta>) {
        match self {
            Self::Wrapped(w) => (w.data, w.meta),
            Self::Bare(items) => (items, None),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawHistoryResponse {
    #[serde(
        default,
        alias = "sessions",
        alias = "history",
        alias = "items",
        deserialize_with = "de_null_default"
    )]
    data: Vec<RawHistoryItem>,
    #[serde(default, alias = "pagination")]
    meta: Option<RawMeta>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryUser {
    #[serde(default, alias = "name")]
    username: Option<String>,
    #[serde(default, alias = "display_name")]
    display_name: Option<String>,
    #[serde(default, alias = "avatar_url")]
    avatar_url: Option<String>,
    #[serde(default, alias = "thumb_url")]
    thumb_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryServerRef {
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryStreamDetails {
    #[serde(default, alias = "video_decision")]
    video_decision: Option<String>,
    #[serde(default, alias = "audio_decision")]
    audio_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bitrate_kbps")]
    bitrate: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    resolution: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryItem {
    #[serde(default, deserialize_with = "de_string_or_num_default")]
    id: String,
    #[serde(default, alias = "server_id", deserialize_with = "de_opt_string_or_num")]
    server_id: Option<String>,
    #[serde(default, alias = "server_name")]
    server_name: Option<String>,
    #[serde(default)]
    server: Option<RawHistoryServerRef>,
    #[serde(default, alias = "user_name", alias = "userName")]
    username: Option<String>,
    #[serde(default, alias = "media_title", alias = "title")]
    media_title: Option<String>,
    #[serde(default, alias = "media_type")]
    media_type: Option<String>,
    #[serde(
        default,
        alias = "show_title",
        alias = "grandparent_title",
        alias = "grandparentTitle"
    )]
    show_title: Option<String>,
    #[serde(default, alias = "season_number", deserialize_with = "de_opt_i32_lenient")]
    season_number: Option<i32>,
    #[serde(default, alias = "episode_number", deserialize_with = "de_opt_i32_lenient")]
    episode_number: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    year: Option<i32>,
    #[serde(default, alias = "poster_url")]
    poster_url: Option<String>,
    #[serde(default, alias = "thumb_path")]
    thumb_path: Option<String>,
    #[serde(default, alias = "duration_ms", deserialize_with = "de_opt_u64_lenient")]
    duration_ms: Option<u64>,
    #[serde(default, rename = "duration", deserialize_with = "de_opt_u64_lenient")]
    duration_secs: Option<u64>,
    #[serde(default, alias = "progress_ms", deserialize_with = "de_opt_u64_lenient")]
    progress_ms: Option<u64>,
    #[serde(
        default,
        alias = "total_duration_ms",
        deserialize_with = "de_opt_u64_lenient"
    )]
    total_duration_ms: Option<u64>,
    #[serde(default, alias = "percent_complete", deserialize_with = "de_opt_f64_lenient")]
    percent_complete: Option<f64>,
    #[serde(default, alias = "started_at")]
    started_at: Option<String>,
    #[serde(default, alias = "stopped_at")]
    stopped_at: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_lenient")]
    watched: Option<bool>,
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    player: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default, alias = "is_transcode", deserialize_with = "de_opt_bool_lenient")]
    is_transcode: Option<bool>,
    #[serde(default, alias = "video_decision")]
    video_decision: Option<String>,
    #[serde(default, alias = "audio_decision")]
    audio_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bitrate_kbps")]
    bitrate: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    resolution: Option<String>,
    #[serde(default, alias = "stream_details")]
    stream_details: Option<RawHistoryStreamDetails>,
    #[serde(default, deserialize_with = "de_opt_history_user")]
    user: Option<RawHistoryUser>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStats {
    #[serde(default, deserialize_with = "de_u32_lenient")]
    active_streams: u32,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    total_users: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    total_sessions: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    recent_violations: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStatsToday {
    #[serde(default, deserialize_with = "de_u64_lenient")]
    today_plays: u64,
    #[serde(default, deserialize_with = "de_f64_lenient")]
    watch_time_hours: f64,
}

#[derive(Debug, Deserialize)]
struct RawActivity {
    #[serde(default, deserialize_with = "de_null_default")]
    plays: Vec<RawPlayPoint>,
    #[serde(default, deserialize_with = "de_null_default")]
    concurrent: Vec<RawConcurrentPoint>,
    #[serde(default)]
    quality: Option<RawQualityBreakdown>,
}

#[derive(Debug, Deserialize)]
struct RawPlayPoint {
    #[serde(default)]
    date: String,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    count: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConcurrentPoint {
    #[serde(default)]
    date: String,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    direct: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    direct_stream: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    transcode: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQualityBreakdown {
    #[serde(default, deserialize_with = "de_u64_lenient")]
    direct_play: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    direct_stream: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    transcode: u64,
}

#[derive(Debug, Deserialize)]
struct RawTopMediaResponse {
    #[serde(default, deserialize_with = "de_null_default")]
    data: Vec<RawTopMediaItem>,
}

#[derive(Debug, Deserialize)]
struct RawTopMediaItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    media_type: String,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    year: Option<i32>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    tmdb_id: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    tvdb_id: Option<i32>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    plays: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    watch_time_ms: u64,
    #[serde(default, deserialize_with = "de_opt_u64_lenient")]
    unique_users: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawUsersResponse {
    #[serde(default, deserialize_with = "de_null_default")]
    data: Vec<RawUser>,
    #[serde(default)]
    meta: Option<RawMeta>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUser {
    #[serde(default, deserialize_with = "de_string_or_num_default")]
    id: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
    #[serde(default)]
    thumb_url: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_lenient")]
    trust_score: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_u64_lenient")]
    total_violations: Option<u64>,
    #[serde(default)]
    server_name: Option<String>,
    #[serde(default)]
    last_activity_at: Option<String>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    session_count: u64,
}

#[derive(Debug, Deserialize)]
struct RawViolationsResponse {
    #[serde(default, deserialize_with = "de_null_default")]
    data: Vec<RawViolation>,
    #[serde(default)]
    meta: Option<RawMeta>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawViolationRule {
    #[serde(default, rename = "type")]
    rule_type: Option<String>,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawViolationUser {
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    avatar_url: Option<String>,
    #[serde(default)]
    thumb_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawViolation {
    #[serde(default, deserialize_with = "de_string_or_num_default")]
    id: String,
    #[serde(default)]
    server_id: Option<String>,
    #[serde(default)]
    server_name: Option<String>,
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    acknowledged: Option<bool>,
    #[serde(default)]
    data: Option<serde_json::Value>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    rule: Option<RawViolationRule>,
    #[serde(default)]
    user: Option<RawViolationUser>,
}

#[async_trait]
impl ActivityMonitorClient for TracearrMonitorClient {
    async fn test_connection(&self) -> Result<MonitorConnectionTestResult> {
        let health: RawHealth = self.get_json("/api/v1/public/health", &[]).await?;
        let servers: Vec<MonitorServerSummary> = health
            .servers
            .into_iter()
            .map(|s| MonitorServerSummary {
                id: s.id,
                name: s.name,
                server_type: s.server_type,
                online: s.online,
                active_streams: s.active_streams,
            })
            .collect();
        let server_name = if servers.len() == 1 {
            servers[0].name.clone()
        } else {
            "Tracearr".to_string()
        };
        Ok(MonitorConnectionTestResult {
            server_name,
            server_version: health.version.unwrap_or_else(|| "unknown".to_string()),
            servers,
        })
    }

    async fn get_streams(&self, server_id: Option<&str>) -> Result<StreamsSnapshot> {
        let mut query = Vec::new();
        if let Some(sid) = server_id.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("serverId", sid.to_string()));
        }
        // Omit `summary=true` because Tracearr omits the `data` array when `summary=true`.
        let (raw_res, health_res) = tokio::join!(
            self.get_json::<RawStreamsResponse>("/api/v1/public/streams", &query),
            self.get_json::<RawHealth>("/api/v1/public/health", &[]),
        );
        let raw = raw_res?;
        let health = health_res.ok();
        let servers = health
            .map(|h| {
                h.servers
                    .into_iter()
                    .map(|s| MonitorServerSummary {
                        id: s.id,
                        name: s.name,
                        server_type: s.server_type,
                        online: s.online,
                        active_streams: s.active_streams,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let streams: Vec<ActiveStreamItem> = raw
            .data
            .into_iter()
            .map(|s| {
                let title = s.media_title.clone().unwrap_or_default();
                let full_title = format_episode_full_title(
                    s.show_title.as_deref(),
                    s.season_number,
                    s.episode_number,
                    &title,
                );
                let decision = normalize_transcode_decision(
                    s.is_transcode.unwrap_or(false),
                    s.video_decision.as_deref(),
                    s.audio_decision.as_deref(),
                );
                ActiveStreamItem {
                    stream_id: s.id,
                    server_id: s.server_id,
                    server_name: s.server_name,
                    username: s.username.unwrap_or_else(|| "Unknown".to_string()),
                    user_avatar_path: s.user_avatar_url.or(s.user_thumb),
                    title,
                    full_title,
                    media_type: s.media_type.unwrap_or_else(|| "unknown".to_string()),
                    show_title: s.show_title,
                    season_number: s.season_number,
                    episode_number: s.episode_number,
                    year: s.year,
                    thumb_path: s.poster_url.or(s.thumb_path),
                    state: s.state.unwrap_or_else(|| "playing".to_string()),
                    progress_percent: compute_progress_percent(s.progress_ms, s.duration_ms),
                    progress_ms: s.progress_ms,
                    duration_ms: s.duration_ms,
                    started_at: s.started_at,
                    is_transcode: decision == "transcode",
                    transcode_decision: decision,
                    video_decision: s.video_decision,
                    audio_decision: s.audio_decision,
                    bitrate_kbps: normalize_bitrate_kbps(s.bitrate),
                    resolution: s.resolution,
                    video_codec: s.source_video_codec_display.or(s.source_video_codec),
                    audio_codec: s.source_audio_codec_display.or(s.source_audio_codec),
                    audio_channels: s.source_audio_channels,
                    stream_video_codec: s.stream_video_codec_display.or(s.stream_video_codec),
                    stream_audio_codec: s.stream_audio_codec_display.or(s.stream_audio_codec),
                    player: s.player,
                    platform: s.platform,
                    device: s.device,
                    product: s.product,
                    ip_address: None,
                    location: None,
                    is_local: None,
                }
            })
            .collect();

        let summary = if let Some(sum) = raw.summary {
            StreamsSummary {
                total: sum.total,
                direct_play: sum.direct_plays,
                direct_stream: sum.direct_streams,
                transcode: sum.transcodes,
                total_bandwidth_kbps: normalize_bitrate_kbps(Some(sum.total_bitrate)).unwrap_or(0),
                lan_bandwidth_kbps: 0,
                wan_bandwidth_kbps: 0,
            }
        } else {
            let mut sum = StreamsSummary {
                total: streams.len() as u32,
                ..Default::default()
            };
            for st in &streams {
                match st.transcode_decision.as_str() {
                    "transcode" => sum.transcode += 1,
                    "direct_stream" => sum.direct_stream += 1,
                    _ => sum.direct_play += 1,
                }
                sum.total_bandwidth_kbps = sum
                    .total_bandwidth_kbps
                    .saturating_add(st.bitrate_kbps.unwrap_or(0));
            }
            sum
        };

        Ok(StreamsSnapshot {
            summary,
            streams,
            servers,
        })
    }

    async fn terminate_stream(&self, req: &TerminateStreamRequest) -> Result<TerminateStreamResult> {
        let stream_id = validate_stream_id(&req.stream_id)?;
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;
        let auth = self.auth_header()?;
        let url = format!("{}/api/v1/public/streams/{stream_id}/terminate", self.base_url);
        let body = json!({
            "reason": req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        });

        // Non-idempotent termination: pace with rate limit only, never auto-retry on 5xx.
        self.resilience
            .acquire_rate_limit(&self.breaker_key, MONITOR_RATE_LIMIT_RPS)
            .await;
        let res = client
            .post(&url)
            .header(AUTHORIZATION, auth)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&e.without_url().to_string())))?;

        let status = res.status();
        if !status.is_success() {
            let headers = res.headers().clone();
            let detail = read_limited_bytes(res, MAX_TERMINATE_ERROR_BYTES)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|v| {
                    v.get("error")
                        .or_else(|| v.get("message"))
                        .and_then(|e| e.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
            let base_msg = match detail {
                Some(d) => format!("Tracearr terminate stream returned HTTP {status}: {d}"),
                None => format!("Tracearr terminate stream returned HTTP {status}"),
            };
            let err = ClassifiedHttpError::from_status_and_headers(status, &headers, base_msg);
            return Err(anyhow::anyhow!("{}", self.scrub(&err.to_string())));
        }

        let parsed: RawTerminateResponse = read_limited_json(res, MAX_MONITOR_JSON_BYTES)
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&format!("{e:#}"))))?;
        Ok(TerminateStreamResult {
            success: parsed.success,
            message: parsed.message,
            termination_log_id: parsed.termination_log_id,
        })
    }

    async fn get_history(&self, query: &HistoryQuery) -> Result<HistoryPage> {
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 100);
        let mut base_params = Vec::new();
        if let Some(sid) = query.server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            base_params.push(("serverId", sid.to_string()));
        }
        if let Some(mt) = query.media_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            base_params.push(("mediaType", mt.to_string()));
        }

        let user_filter = query
            .user
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let search_filter = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let dec_filter = query
            .transcode_decision
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let filtered = user_filter.is_some() || search_filter.is_some() || dec_filter.is_some();

        let map_item = |h: RawHistoryItem| {
            let title = h.media_title.clone().unwrap_or_default();
            let full_title = format_episode_full_title(
                h.show_title.as_deref(),
                h.season_number,
                h.episode_number,
                &title,
            );
            let details = h.stream_details;
            let video_decision = h
                .video_decision
                .or_else(|| details.as_ref().and_then(|d| d.video_decision.clone()));
            let audio_decision = h
                .audio_decision
                .or_else(|| details.as_ref().and_then(|d| d.audio_decision.clone()));
            let decision = normalize_transcode_decision(
                h.is_transcode.unwrap_or(false),
                video_decision.as_deref(),
                audio_decision.as_deref(),
            );
            let user_obj = h.user;
            let username = user_obj
                .as_ref()
                .and_then(|u| u.username.clone().or_else(|| u.display_name.clone()))
                .or(h.username)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Unknown".to_string());
            let avatar = user_obj.and_then(|u| u.avatar_url.or(u.thumb_url));
            let server_id = h
                .server_id
                .or_else(|| h.server.as_ref().and_then(|s| s.id.clone()));
            let server_name = h
                .server_name
                .or_else(|| h.server.as_ref().and_then(|s| s.name.clone()));
            let duration_secs = h
                .duration_ms
                .map(|ms| ms / 1000)
                .or(h.duration_secs)
                .unwrap_or(0);
            let progress_percent = h
                .total_duration_ms
                .filter(|&t| t > 0)
                .map(|t| compute_progress_percent(h.progress_ms, Some(t)))
                .or_else(|| {
                    h.percent_complete
                        .filter(|p| p.is_finite())
                        .map(|p| p.clamp(0.0, 100.0).round() as u8)
                });
            let bitrate_kbps = h
                .bitrate
                .or_else(|| details.as_ref().and_then(|d| d.bitrate));
            let resolution = h
                .resolution
                .or_else(|| details.as_ref().and_then(|d| d.resolution.clone()));
            HistoryItem {
                id: h.id,
                server_id,
                server_name,
                username,
                user_avatar_path: avatar,
                title,
                full_title,
                media_type: h.media_type.unwrap_or_else(|| "unknown".to_string()),
                show_title: h.show_title,
                season_number: h.season_number,
                episode_number: h.episode_number,
                year: h.year,
                thumb_path: h.poster_url.or(h.thumb_path),
                started_at: h.started_at,
                stopped_at: h.stopped_at,
                duration_secs,
                watched: h.watched.unwrap_or(false),
                progress_percent,
                is_transcode: decision == "transcode",
                transcode_decision: decision,
                video_decision,
                audio_decision,
                bitrate_kbps,
                resolution,
                player: h.player,
                platform: h.platform,
                device: h.device,
                ip_address: None,
                location: None,
            }
        };

        if !filtered {
            let mut params = base_params;
            params.push(("page", page.to_string()));
            params.push(("pageSize", page_size.to_string()));
            let payload: RawHistoryPayload = self.get_json("/api/v1/public/history", &params).await?;
            let (raw_items, meta) = payload.into_parts();
            let items: Vec<HistoryItem> = raw_items.into_iter().map(map_item).collect();
            return Ok(HistoryPage {
                total: meta.as_ref().map_or(items.len() as u64, |m| m.total),
                page: meta.as_ref().map_or(page, |m| m.page.max(1)),
                page_size: meta.as_ref().map_or(page_size, |m| m.page_size.max(1)),
                items,
            });
        }

        // Client-side filter active: scan bounded upstream pages before slicing.
        let mut matched = Vec::new();
        for scan_page in 1..=MAX_FILTER_SCAN_PAGES {
            let mut params = base_params.clone();
            params.push(("page", scan_page.to_string()));
            params.push(("pageSize", "100".to_string()));
            let payload: RawHistoryPayload = self.get_json("/api/v1/public/history", &params).await?;
            let (raw_items, meta) = payload.into_parts();
            let fetched_len = raw_items.len();
            let total_pages = meta
                .as_ref()
                .and_then(|m| m.total_pages)
                .or_else(|| {
                    meta
                        .as_ref()
                        .map(|m| m.total.div_ceil(m.page_size.max(1) as u64) as u32)
                });
            for h in raw_items {
                let it = map_item(h);
                if let Some(ref u) = user_filter
                    && !it.username.trim().eq_ignore_ascii_case(u)
                {
                    continue;
                }
                if let Some(ref s) = search_filter
                    && !it.full_title.to_ascii_lowercase().contains(s)
                    && !it.username.to_ascii_lowercase().contains(s)
                {
                    continue;
                }
                if let Some(ref d) = dec_filter
                    && it.transcode_decision != *d
                {
                    continue;
                }
                matched.push(it);
            }
            if fetched_len < 100 || total_pages.is_some_and(|tp| scan_page >= tp) {
                break;
            }
        }
        let total = matched.len() as u64;
        let start = ((page - 1) as usize).saturating_mul(page_size as usize);
        let items = matched
            .into_iter()
            .skip(start)
            .take(page_size as usize)
            .collect();
        Ok(HistoryPage {
            total,
            page,
            page_size,
            items,
        })
    }

    async fn get_stats(&self, days: u32, server_id: Option<&str>) -> Result<ActivityStatsSnapshot> {
        let clamped_days = days.clamp(1, 365);
        let mut srv_param = Vec::new();
        if let Some(sid) = server_id.map(str::trim).filter(|s| !s.is_empty()) {
            srv_param.push(("serverId", sid.to_string()));
        }
        let mut act_params = srv_param.clone();
        act_params.push(("period", period_for_days(clamped_days).to_string()));

        let mut tm_movie_params = vec![
            ("media_type", "movie".to_string()),
            ("days", clamped_days.to_string()),
            ("pageSize", "5".to_string()),
        ];
        let mut tm_ep_params = vec![
            ("media_type", "episode".to_string()),
            ("days", clamped_days.to_string()),
            ("pageSize", "5".to_string()),
        ];
        if let Some(sid) = server_id.map(str::trim).filter(|s| !s.is_empty()) {
            tm_movie_params.push(("server_id", sid.to_string()));
            tm_ep_params.push(("server_id", sid.to_string()));
        }
        let top_users_query = MonitorUserQuery {
            page: 1,
            page_size: 100,
            search: None,
            server_id: server_id.map(str::to_string),
        };

        let (stats_res, today_res, activity_res, top_movies_res, top_shows_res, users_res) = tokio::join!(
            self.get_json::<RawStats>("/api/v1/public/stats", &srv_param),
            self.get_json::<RawStatsToday>("/api/v1/public/stats/today", &srv_param),
            self.get_json::<RawActivity>("/api/v1/public/activity", &act_params),
            self.get_json::<RawTopMediaResponse>("/api/v2/public/top-media", &tm_movie_params),
            self.get_json::<RawTopMediaResponse>("/api/v2/public/top-media", &tm_ep_params),
            self.get_users(&top_users_query),
        );

        let stats = stats_res?;
        let today = today_res.ok();
        let activity = activity_res.ok();

        let (direct_play_count, direct_stream_count, transcode_count, trends) =
            if let Some(act) = activity {
                let q = act.quality;
                let dp = q.as_ref().map_or(0, |x| x.direct_play);
                let ds = q.as_ref().map_or(0, |x| x.direct_stream);
                let tr = q.as_ref().map_or(0, |x| x.transcode);
                let mut conc_map = std::collections::HashMap::new();
                for c in act.concurrent {
                    conc_map.insert(c.date, (c.direct, c.direct_stream, c.transcode));
                }
                let points = act
                    .plays
                    .into_iter()
                    .map(|p| {
                        let (d, ds_p, t_p) = conc_map.get(&p.date).copied().unwrap_or((0, 0, 0));
                        ActivityTrendPoint {
                            date: p.date,
                            plays: p.count,
                            direct_play: d,
                            direct_stream: ds_p,
                            transcode: t_p,
                        }
                    })
                    .collect();
                (dp, ds, tr, points)
            } else {
                (0, 0, 0, Vec::new())
            };

        let map_top_media = |resp: RawTopMediaResponse| -> Vec<TopMediaItem> {
            resp.data
                .into_iter()
                .map(|m| TopMediaItem {
                    title: m.title,
                    media_type: m.media_type,
                    year: m.year,
                    plays: m.plays,
                    duration_secs: m.watch_time_ms / 1000,
                    unique_users: m.unique_users,
                    thumb_path: None,
                    tmdb_id: m.tmdb_id,
                    imdb_id: m.imdb_id,
                    tvdb_id: m.tvdb_id,
                })
                .collect()
        };
        let top_movies = top_movies_res.map(map_top_media).unwrap_or_default();
        let top_shows = top_shows_res.map(map_top_media).unwrap_or_default();

        let top_users = users_res
            .map(|p| {
                let mut rows: Vec<TopUserItem> = p
                    .items
                    .into_iter()
                    .map(|u| TopUserItem {
                        username: u.username,
                        display_name: u.display_name,
                        plays: u.total_plays,
                        duration_secs: u.total_duration_secs.unwrap_or(0),
                        avatar_path: u.avatar_path,
                    })
                    .collect();
                rows.sort_by_key(|a| std::cmp::Reverse(a.plays));
                rows.truncate(5);
                rows
            })
            .unwrap_or_default();

        Ok(ActivityStatsSnapshot {
            days: clamped_days,
            active_streams: stats.active_streams,
            total_users: stats.total_users,
            total_sessions: stats.total_sessions,
            today_plays: today.as_ref().map(|t| t.today_plays),
            watch_time_hours: today.as_ref().map(|t| t.watch_time_hours),
            recent_violations: Some(stats.recent_violations),
            direct_play_count,
            direct_stream_count,
            transcode_count,
            trends,
            top_movies,
            top_shows,
            top_users,
        })
    }

    async fn get_users(&self, query: &MonitorUserQuery) -> Result<MonitorUserPage> {
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 100);
        let mut base_params = Vec::new();
        if let Some(sid) = query.server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            base_params.push(("serverId", sid.to_string()));
        }
        let search_filter = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let map_user = |u: RawUser| MonitorUserItem {
            id: u.id,
            username: u.username,
            display_name: u.display_name,
            avatar_path: u.avatar_url.or(u.thumb_url),
            role: u.role,
            trust_score: u.trust_score,
            total_violations: u.total_violations,
            total_plays: u.session_count,
            total_duration_secs: None,
            last_seen_at: u.last_activity_at,
            server_name: u.server_name,
        };

        if let Some(ref s) = search_filter {
            let mut matched = Vec::new();
            for scan_page in 1..=MAX_FILTER_SCAN_PAGES {
                let mut params = base_params.clone();
                params.push(("page", scan_page.to_string()));
                params.push(("pageSize", "100".to_string()));
                let raw: RawUsersResponse = self.get_json("/api/v1/public/users", &params).await?;
                let fetched_len = raw.data.len();
                let total_pages = raw
                    .meta
                    .as_ref()
                    .and_then(|m| m.total_pages)
                    .or_else(|| {
                        raw.meta
                            .as_ref()
                            .map(|m| m.total.div_ceil(m.page_size.max(1) as u64) as u32)
                    });
                for u in raw.data.into_iter().map(map_user) {
                    if u.username.to_ascii_lowercase().contains(s)
                        || u.display_name
                            .as_deref()
                            .is_some_and(|d| d.to_ascii_lowercase().contains(s))
                    {
                        matched.push(u);
                    }
                }
                if fetched_len < 100 || total_pages.is_some_and(|tp| scan_page >= tp) {
                    break;
                }
            }
            let total = matched.len() as u64;
            let start = ((page - 1) as usize).saturating_mul(page_size as usize);
            let items = matched
                .into_iter()
                .skip(start)
                .take(page_size as usize)
                .collect();
            return Ok(MonitorUserPage {
                total,
                page,
                page_size,
                items,
            });
        }

        let mut params = base_params;
        params.push(("page", page.to_string()));
        params.push(("pageSize", page_size.to_string()));
        let raw: RawUsersResponse = self.get_json("/api/v1/public/users", &params).await?;
        let items: Vec<MonitorUserItem> = raw.data.into_iter().map(map_user).collect();
        let meta = raw.meta;
        Ok(MonitorUserPage {
            total: meta.as_ref().map_or(items.len() as u64, |m| m.total),
            page: meta.as_ref().map_or(page, |m| m.page.max(1)),
            page_size: meta.as_ref().map_or(page_size, |m| m.page_size.max(1)),
            items,
        })
    }

    async fn get_violations(&self, query: &MonitorViolationQuery) -> Result<MonitorViolationPage> {
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 100);
        let mut params = vec![
            ("page", page.to_string()),
            ("pageSize", page_size.to_string()),
        ];
        if let Some(sid) = query.server_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("serverId", sid.to_string()));
        }
        if let Some(sev) = query.severity.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("severity", sev.to_string()));
        }
        if let Some(ack) = query.acknowledged {
            params.push(("acknowledged", ack.to_string()));
        }

        let raw: RawViolationsResponse = self.get_json("/api/v1/public/violations", &params).await?;
        let items: Vec<MonitorViolationItem> = raw
            .data
            .into_iter()
            .map(|v| {
                let summary = v
                    .data
                    .as_ref()
                    .and_then(|d| d.get("message").or_else(|| d.get("reason")))
                    .and_then(|m| m.as_str())
                    .map(str::to_string);
                let rule = v.rule;
                let user = v.user;
                MonitorViolationItem {
                    id: v.id,
                    server_id: v.server_id,
                    server_name: v.server_name,
                    severity: v.severity.unwrap_or_else(|| "unknown".to_string()),
                    acknowledged: v.acknowledged.unwrap_or(false),
                    rule_name: rule
                        .as_ref()
                        .map(|r| r.name.clone())
                        .unwrap_or_else(|| "Rule Violation".to_string()),
                    rule_type: rule.and_then(|r| r.rule_type),
                    username: user.as_ref().and_then(|u| u.username.clone()),
                    user_avatar_path: user.and_then(|u| u.avatar_url.or(u.thumb_url)),
                    created_at: v.created_at,
                    summary,
                }
            })
            .collect();
        let meta = raw.meta;
        Ok(MonitorViolationPage {
            supported: true,
            total: meta.as_ref().map_or(items.len() as u64, |m| m.total),
            page: meta.as_ref().map_or(page, |m| m.page.max(1)),
            page_size: meta.as_ref().map_or(page_size, |m| m.page_size.max(1)),
            items,
        })
    }

    async fn fetch_artwork(&self, path: &str) -> Result<MonitorArtworkPayload> {
        let url = build_same_origin_artwork_url(&self.base_url, path)
            .map_err(|e| ActivityMonitorArtworkError::InvalidPath(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let auth = self
            .auth_header()
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let res = self
            .resilience
            .send_with_retry(&self.breaker_key, || {
                client.get(&url).header(AUTHORIZATION, auth.clone())
            })
            .await
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let status = res.status();
        if matches!(status, reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE) {
            return Err(ActivityMonitorArtworkError::NotFound.into());
        }
        if !status.is_success() {
            return Err(
                ActivityMonitorArtworkError::Upstream(format!("HTTP {status}")).into(),
            );
        }
        let content_type = ensure_raster_image_content_type(res.headers())
            .map_err(|e| ActivityMonitorArtworkError::Upstream(e.to_string()))?;
        let bytes = read_limited_bytes(res, MAX_MONITOR_ARTWORK_BYTES)
            .await
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        Ok(MonitorArtworkPayload {
            content_type,
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::ActivityMonitorType;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_client(base_url: &str) -> TracearrMonitorClient {
        TracearrMonitorClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            MonitorConnectionInfo {
                monitor_type: ActivityMonitorType::Tracearr,
                base_url: base_url.to_string(),
                api_token: SecretString::from("trr_pub_supersecret".to_string()),
                allow_insecure_tls: false,
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn tracearr_test_streams_terminate_history_stats_users_violations_and_artwork() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/health"))
            .and(header("authorization", "Bearer trr_pub_supersecret"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "ok",
                "version": "3.5.0",
                "servers": [
                    { "id": "srv-1", "name": "Home Plex", "type": "plex", "online": true, "activeStreams": 1 }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/streams"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "st-42",
                    "serverId": "srv-1",
                    "serverName": "Home Plex",
                    "username": "alice",
                    "mediaTitle": "Harvest",
                    "mediaType": "episode",
                    "showTitle": "Andor",
                    "seasonNumber": 2,
                    "episodeNumber": 3,
                    "durationMs": 3000000,
                    "progressMs": 1500000,
                    "state": "playing",
                    "isTranscode": true,
                    "videoDecision": "transcode",
                    "audioDecision": "copy",
                    "bitrate": 8500,
                    "resolution": "1080p",
                    "sourceVideoCodecDisplay": "HEVC",
                    "streamVideoCodecDisplay": "H264",
                    "player": "Shield TV",
                    "platform": "Android TV"
                }],
                "summary": {
                    "total": 1,
                    "transcodes": 1,
                    "audioTranscodes": 0,
                    "directStreams": 0,
                    "directPlays": 0,
                    "totalBitrate": "45.2 Mbps"
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v1/public/streams/st-42/terminate"))
            .and(body_json(json!({ "reason": "Maintenance" })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "success": true,
                "terminationLogId": "term-1",
                "message": "Stopped"
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "h-1",
                    "mediaTitle": "Dune: Part Two",
                    "mediaType": "movie",
                    "durationMs": 9900000,
                    "watched": true,
                    "isTranscode": false,
                    "videoDecision": "direct play",
                    "user": { "username": "bob" }
                }],
                "meta": { "total": 1, "page": 1, "pageSize": 25 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "activeStreams": 1, "totalUsers": 4, "totalSessions": 120, "recentViolations": 2
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/stats/today"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "todayPlays": 7, "watchTimeHours": 9.5
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/activity"))
            .and(query_param("period", "month"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "plays": [{ "date": "2027-01-01", "count": 7 }],
                "concurrent": [{ "date": "2027-01-01", "direct": 5, "directStream": 1, "transcode": 1 }],
                "quality": { "directPlay": 80, "directStream": 20, "transcode": 20 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v2/public/top-media"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/users"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "u-1", "username": "alice", "displayName": "Alice",
                    "trustScore": 92, "totalViolations": 1, "sessionCount": 42
                }],
                "meta": { "total": 1, "page": 1, "pageSize": 25 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/public/violations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "v-1", "severity": "high", "acknowledged": false,
                    "createdAt": "2027-01-01T10:00:00Z",
                    "rule": { "id": "r-1", "type": "impossible_travel", "name": "Impossible Travel" },
                    "user": { "username": "alice" },
                    "data": { "message": "NYC to London in 10m" }
                }],
                "meta": { "total": 1, "page": 1, "pageSize": 25 }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/api/v1/images/poster.jpg"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/jpeg")
                    .set_body_bytes(b"\xff\xd8\xff\xe0".to_vec()),
            )
            .mount(&server)
            .await;

        let client = make_client(&server.uri());
        let info = client.test_connection().await.unwrap();
        assert_eq!(info.server_name, "Home Plex");
        assert_eq!(info.server_version, "3.5.0");

        let streams = client.get_streams(None).await.unwrap();
        assert_eq!(streams.summary.transcode, 1);
        assert_eq!(streams.summary.total_bandwidth_kbps, 45_200);
        assert_eq!(streams.streams[0].full_title, "Andor - S02E03 - Harvest");
        assert_eq!(streams.streams[0].progress_percent, 50);

        let term = client
            .terminate_stream(&TerminateStreamRequest {
                stream_id: "st-42".to_string(),
                reason: Some("Maintenance".to_string()),
            })
            .await
            .unwrap();
        assert!(term.success);
        assert_eq!(term.termination_log_id.as_deref(), Some("term-1"));

        // Reject path injection in stream_id and SSRF/traversal in artwork path.
        assert!(
            client
                .terminate_stream(&TerminateStreamRequest {
                    stream_id: "../admin".to_string(),
                    reason: None,
                })
                .await
                .is_err()
        );
        assert!(client.fetch_artwork("http://169.254.169.254/x").await.is_err());
        assert!(client.fetch_artwork("/api/../secret").await.is_err());

        let hist = client
            .get_history(&HistoryQuery {
                page: 1,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(hist.items.len(), 1);
        assert_eq!(hist.items[0].username, "bob");
        assert_eq!(hist.items[0].duration_secs, 9900);

        let stats = client.get_stats(30, None).await.unwrap();
        assert_eq!(stats.total_sessions, 120);
        assert_eq!(stats.today_plays, Some(7));
        assert_eq!(stats.recent_violations, Some(2));
        assert_eq!(stats.trends.len(), 1);
        assert!(stats.top_movies.is_empty()); // v2 404 degraded cleanly

        let users = client
            .get_users(&MonitorUserQuery::default())
            .await
            .unwrap();
        assert_eq!(users.items[0].trust_score, Some(92));

        let violations = client
            .get_violations(&MonitorViolationQuery::default())
            .await
            .unwrap();
        assert!(violations.supported);
        assert_eq!(violations.items[0].rule_name, "Impossible Travel");

        let art = client.fetch_artwork("/api/v1/images/poster.jpg").await.unwrap();
        assert_eq!(art.content_type, "image/jpeg");
        assert_eq!(art.bytes.len(), 4);
    }

    #[tokio::test]
    async fn tracearr_redacts_token_on_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/health"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let client = make_client(&server.uri());
        let err = client.test_connection().await.unwrap_err().to_string();
        assert!(!err.contains("trr_pub_supersecret"));
        assert!(err.contains("401"));
    }

    #[test]
    fn parse_bitrate_kbps_handles_units_and_numbers() {
        assert_eq!(parse_bitrate_kbps_str("45.2 Mbps"), 45_200);
        assert_eq!(parse_bitrate_kbps_str("8500 kbps"), 8_500);
        assert_eq!(parse_bitrate_kbps_str("1.5 Gbps"), 1_500_000);
        assert_eq!(parse_bitrate_kbps_str("500000 bps"), 500);
        assert_eq!(parse_bitrate_kbps_str("0"), 0);
        assert_eq!(parse_bitrate_kbps_str(""), 0);
        assert_eq!(period_for_days(7), "week");
        assert_eq!(period_for_days(30), "month");
        assert_eq!(period_for_days(90), "year");
    }

    #[tokio::test]
    async fn tracearr_handles_nullable_fields_and_filtered_history_page_two() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/streams"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "st-null",
                    "mediaTitle": "Unknown",
                    "isTranscode": null
                }],
                "summary": {
                    "total": 1,
                    "totalBitrate": null
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "status": "ok", "servers": [] })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/violations"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "v-null",
                    "severity": null,
                    "acknowledged": null,
                    "createdAt": "2027-01-01T10:00:00Z"
                }],
                "meta": { "total": 1, "page": 1, "pageSize": 25 }
            })))
            .mount(&server)
            .await;

        let mut page1_rows = Vec::new();
        for i in 0..100 {
            page1_rows.push(json!({
                "id": format!("h-1-{i}"),
                "mediaTitle": "Other Movie",
                "isTranscode": null,
                "watched": null,
                "user": { "username": "alice" }
            }));
        }
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "1"))
            .and(query_param("pageSize", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": page1_rows,
                "meta": { "total": 101, "page": 1, "pageSize": 100, "totalPages": 2 }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "2"))
            .and(query_param("pageSize", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "id": "h-match",
                    "mediaTitle": "Blade Runner 2049",
                    "isTranscode": null,
                    "watched": true,
                    "user": { "username": "bob" }
                }],
                "meta": { "total": 101, "page": 2, "pageSize": 100, "totalPages": 2 }
            })))
            .mount(&server)
            .await;

        let client = make_client(&server.uri());
        let streams = client.get_streams(None).await.unwrap();
        assert_eq!(streams.streams.len(), 1);
        assert_eq!(streams.summary.total_bandwidth_kbps, 0);
        assert!(!streams.streams[0].is_transcode);

        // Ensure get_streams never sends summary=true
        let received = server.received_requests().await.unwrap();
        let streams_req = received
            .iter()
            .find(|r| r.url.path() == "/api/v1/public/streams")
            .unwrap();
        assert!(!streams_req.url.query().unwrap_or("").contains("summary=true"));

        let viol = client.get_violations(&MonitorViolationQuery::default()).await.unwrap();
        assert_eq!(viol.items[0].severity, "unknown");
        assert!(!viol.items[0].acknowledged);

        let hist = client
            .get_history(&HistoryQuery {
                page: 1,
                page_size: 25,
                search: Some("Blade Runner".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(hist.total, 1);
        assert_eq!(hist.items[0].id, "h-match");
    }

    #[tokio::test]
    async fn tracearr_history_accepts_real_world_schema_quirks_and_surfaces_json_error_cause() {
        let server = MockServer::start().await;

        // 1. Mixed real-world quirks: formatted bitrate string, string/float/negative durations,
        // numeric id/resolution, string user, string total/limit/null page, and snake_case +
        // nested stream_details.
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    {
                        "id": 9001,
                        "mediaTitle": "Interstellar",
                        "mediaType": "movie",
                        "durationMs": "5400000.4",
                        "progressMs": -120,
                        "totalDurationMs": "6000000",
                        "bitrate": "14.5 Mbps",
                        "resolution": 1080,
                        "watched": 1,
                        "isTranscode": "true",
                        "user": "alice"
                    },
                    {
                        "id": "h-snake",
                        "user_name": "charlie",
                        "media_title": "Pilot",
                        "grandparent_title": "Severance",
                        "media_type": "episode",
                        "season_number": "1",
                        "episode_number": 1.0,
                        "duration": 3300,
                        "percent_complete": 92.4,
                        "server": { "id": 7, "name": "Plex Main" },
                        "stream_details": {
                            "video_decision": "copy",
                            "audio_decision": "transcode",
                            "bitrate": "8500 kbps",
                            "resolution": "4K"
                        }
                    }
                ],
                "meta": { "total": "42", "page": null, "limit": "25", "totalPages": "2" }
            })))
            .mount(&server)
            .await;

        // 2. Null data array
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": null,
                "meta": { "total": 0, "page": 2, "pageSize": 25 }
            })))
            .mount(&server)
            .await;

        // 3. Bare JSON array
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "3"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "id": "bare-1",
                    "title": "Andor",
                    "mediaType": "episode",
                    "user": { "displayName": "Mon Mothma" },
                    "durationMs": 2700000
                }
            ])))
            .mount(&server)
            .await;

        // 4. Malformed non-JSON body preserves serde cause while redacting token
        Mock::given(method("GET"))
            .and(path("/api/v1/public/history"))
            .and(query_param("page", "4"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<html>not json trr_pub_secret_token</html>"),
            )
            .mount(&server)
            .await;

        let client = make_client(&server.uri());
        let p1 = client
            .get_history(&HistoryQuery {
                page: 1,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(p1.total, 42);
        assert_eq!(p1.page, 1);
        assert_eq!(p1.page_size, 25);
        assert_eq!(p1.items.len(), 2);

        let a = &p1.items[0];
        assert_eq!(a.id, "9001");
        assert_eq!(a.username, "alice");
        assert_eq!(a.duration_secs, 5400);
        assert_eq!(a.progress_percent, Some(0));
        assert_eq!(a.bitrate_kbps, Some(14_500));
        assert_eq!(a.resolution.as_deref(), Some("1080"));
        assert!(a.watched);
        assert!(a.is_transcode);

        let b = &p1.items[1];
        assert_eq!(b.username, "charlie");
        assert_eq!(b.server_id.as_deref(), Some("7"));
        assert_eq!(b.server_name.as_deref(), Some("Plex Main"));
        assert_eq!(b.season_number, Some(1));
        assert_eq!(b.episode_number, Some(1));
        assert_eq!(b.duration_secs, 3300);
        assert_eq!(b.progress_percent, Some(92));
        assert_eq!(b.bitrate_kbps, Some(8500));
        assert_eq!(b.resolution.as_deref(), Some("4K"));
        assert_eq!(b.transcode_decision, "transcode");

        let p2 = client
            .get_history(&HistoryQuery {
                page: 2,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(p2.items.is_empty());

        let p3 = client
            .get_history(&HistoryQuery {
                page: 3,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(p3.items.len(), 1);
        assert_eq!(p3.items[0].username, "Mon Mothma");
        assert_eq!(p3.items[0].duration_secs, 2700);

        let err = client
            .get_history(&HistoryQuery {
                page: 4,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("Invalid Tracearr response for /api/v1/public/history"), "err={err}");
        assert!(err.contains("expected value"), "missing serde cause in err={err}");
        assert!(!err.contains("trr_pub_secret_token"), "secret leaked in err={err}");
    }
}
