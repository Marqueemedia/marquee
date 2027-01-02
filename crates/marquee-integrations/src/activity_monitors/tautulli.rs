//! Tautulli streaming activity monitor adapter (`/api/v2`).
//!
//! Owns [`TautulliMonitorClient`] implementing [`ActivityMonitorClient`] via `POST /api/v2`
//! with `X-Api-Key` header plus form-encoded `apikey` (keeping keys out of URLs/logs). Handles
//! Tautulli's mixed string-or-number JSON payloads cleanly via flexible deserializers.
//! Does *not* own DB persistence (`marquee-core`) or Tracearr REST (`tracearr.rs`).
//! Invariants: never auto-retries `terminate_session`; returns `supported: false` for violations;
//! validates relative Plex artwork paths before calling `pms_image_proxy`; redacts API keys.

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::DateTime;
use reqwest::header::HeaderValue;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::http::{HttpClientFactory, read_limited_bytes, read_limited_json};
use crate::resilience::{ClassifiedHttpError, HttpResilience};

use super::{
    ActiveStreamItem, ActivityMonitorArtworkError, ActivityMonitorClient, ActivityStatsSnapshot,
    ActivityTrendPoint, HistoryItem, HistoryPage, HistoryQuery, MAX_MONITOR_ARTWORK_BYTES,
    MAX_MONITOR_JSON_BYTES, MONITOR_RATE_LIMIT_RPS, MonitorArtworkPayload, MonitorConnectionInfo,
    MonitorConnectionTestResult, MonitorUserItem, MonitorUserPage, MonitorUserQuery,
    MonitorViolationPage, MonitorViolationQuery, StreamsSnapshot, StreamsSummary,
    TerminateStreamRequest, TerminateStreamResult, TopMediaItem, TopUserItem,
    compute_progress_percent, ensure_raster_image_content_type, format_episode_full_title,
    monitor_origin_key, normalize_monitor_base_url, normalize_transcode_decision,
    scrub_monitor_error, validate_relative_artwork_path, validate_stream_id,
};

/// Deserializes an optional JSON number or numeric string (treating `""`/`null` as `None`).
fn de_opt_u64_flex<'de, D>(de: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(de)?;
    Ok(match val {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<u64>()
                    .ok()
                    .or_else(|| t.parse::<f64>().ok().map(|f| f.max(0.0) as u64))
            }
        }
        _ => None,
    })
}

fn de_opt_i32_flex<'de, D>(de: D) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(de)?;
    Ok(match val {
        Some(Value::Number(n)) => n.as_i64().and_then(|v| i32::try_from(v).ok()),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                t.parse::<i32>().ok()
            }
        }
        _ => None,
    })
}

fn de_opt_string_flex<'de, D>(de: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(de)?;
    Ok(match val {
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    })
}

fn de_opt_bool_flex<'de, D>(de: D) -> std::result::Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<Value>::deserialize(de)?;
    Ok(match val {
        Some(Value::Bool(b)) => Some(b),
        Some(Value::Number(n)) => Some(n.as_i64().unwrap_or(0) != 0),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => Some(true),
            "0" | "false" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    })
}

fn unix_to_rfc3339(ts: Option<u64>) -> Option<String> {
    let secs = ts.filter(|&v| v > 0)?;
    DateTime::from_timestamp(i64::try_from(secs).ok()?, 0).map(|dt| dt.to_rfc3339())
}

#[derive(Clone)]
pub struct TautulliMonitorClient {
    http: HttpClientFactory,
    resilience: HttpResilience,
    base_url: String,
    api_token: SecretString,
    allow_insecure_tls: bool,
    breaker_key: String,
}

impl TautulliMonitorClient {
    pub fn new(
        http: HttpClientFactory,
        resilience: HttpResilience,
        conn: MonitorConnectionInfo,
    ) -> Result<Self> {
        let base_url = normalize_monitor_base_url(&conn.base_url)?;
        if conn.api_token.expose_secret().trim().is_empty() {
            bail!("Tautulli API key must not be empty");
        }
        let breaker_key = monitor_origin_key("tautulli", &base_url);
        Ok(Self {
            http,
            resilience,
            base_url,
            api_token: conn.api_token,
            allow_insecure_tls: conn.allow_insecure_tls,
            breaker_key,
        })
    }

    fn scrub(&self, msg: &str) -> String {
        scrub_monitor_error(msg, self.api_token.expose_secret())
    }

    fn api_key_header(&self) -> Result<HeaderValue> {
        HeaderValue::from_str(self.api_token.expose_secret().trim())
            .context("Invalid Tautulli API key header value")
    }

    fn build_form(&self, cmd: &str, params: &[(&str, String)]) -> Vec<(String, String)> {
        let mut form = Vec::with_capacity(params.len() + 2);
        form.push(("cmd".to_string(), cmd.to_string()));
        form.push((
            "apikey".to_string(),
            self.api_token.expose_secret().trim().to_string(),
        ));
        for (k, v) in params {
            form.push(((*k).to_string(), v.clone()));
        }
        form
    }

    async fn post_cmd<T: serde::de::DeserializeOwned>(
        &self,
        cmd: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;
        let url = format!("{}/api/v2", self.base_url);
        let key_hdr = self.api_key_header()?;
        let form = self.build_form(cmd, params);
        let res = self
            .resilience
            .send_with_retry(&self.breaker_key, || {
                client
                    .post(&url)
                    .header("X-Api-Key", key_hdr.clone())
                    .form(&form)
            })
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&e.to_string())))?;

        let status = res.status();
        if !status.is_success() {
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("Tautulli cmd={cmd} returned HTTP {status}"),
            );
            return Err(anyhow::anyhow!("{}", self.scrub(&err.to_string())));
        }

        let env: RawEnvelope = read_limited_json(res, MAX_MONITOR_JSON_BYTES)
            .await
            .map_err(|e| anyhow::anyhow!("Invalid Tautulli response for {cmd}: {}", self.scrub(&e.to_string())))?;
        if !env.response.result.eq_ignore_ascii_case("success") {
            let msg = env
                .response
                .message
                .unwrap_or_else(|| format!("Tautulli cmd={cmd} failed"));
            bail!("{}", self.scrub(&msg));
        }
        let data = env
            .response
            .data
            .ok_or_else(|| anyhow::anyhow!("Tautulli cmd={cmd} returned empty data"))?;
        serde_json::from_value(data)
            .map_err(|e| anyhow::anyhow!("Invalid Tautulli payload for {cmd}: {}", self.scrub(&e.to_string())))
    }
}

#[derive(Debug, Deserialize)]
struct RawEnvelope {
    response: RawInner,
}

#[derive(Debug, Deserialize)]
struct RawInner {
    #[serde(default)]
    result: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    data: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RawTautulliInfo {
    #[serde(default)]
    tautulli_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawActivity {
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    stream_count: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    stream_count_direct_play: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    stream_count_direct_stream: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    stream_count_transcode: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    total_bandwidth: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    lan_bandwidth: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    wan_bandwidth: Option<u64>,
    #[serde(default)]
    sessions: Vec<RawSession>,
}

#[derive(Debug, Deserialize)]
struct RawSession {
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    session_key: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    friendly_name: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user_thumb: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    full_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    grandparent_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    media_type: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    parent_media_index: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    media_index: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    year: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    thumb: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    state: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    progress_percent: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    view_offset: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    duration: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    transcode_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    video_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    audio_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    bandwidth: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    bitrate: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    video_full_resolution: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    video_codec: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    audio_codec: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    audio_channels: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    stream_video_codec: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    stream_audio_codec: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    player: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    platform: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    device: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    product: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    ip_address: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    location: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_flex")]
    local: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawHistoryData {
    #[serde(default, deserialize_with = "de_opt_u64_flex", rename = "recordsTotal")]
    records_total: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex", rename = "recordsFiltered")]
    records_filtered: Option<u64>,
    #[serde(default)]
    data: Vec<RawHistoryRow>,
}

#[derive(Debug, Deserialize)]
struct RawHistoryRow {
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    row_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    started: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    stopped: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    duration: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    friendly_name: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    full_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    grandparent_title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    media_type: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    parent_media_index: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    media_index: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    year: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    thumb: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    percent_complete: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    watched_status: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    transcode_decision: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    platform: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    player: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    ip_address: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawStatCard {
    #[serde(default)]
    stat_id: String,
    #[serde(default)]
    rows: Vec<RawStatRow>,
}

#[derive(Debug, Deserialize)]
struct RawStatRow {
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_flex")]
    year: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    total_plays: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    total_duration: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    thumb: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    friendly_name: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user_thumb: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawGraphSeries {
    #[serde(default)]
    name: String,
    #[serde(default)]
    data: Vec<u64>,
}

#[derive(Debug, Deserialize)]
struct RawGraphData {
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    series: Vec<RawGraphSeries>,
}

#[derive(Debug, Deserialize)]
struct RawUsersTable {
    #[serde(default, deserialize_with = "de_opt_u64_flex", rename = "recordsTotal")]
    records_total: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex", rename = "recordsFiltered")]
    records_filtered: Option<u64>,
    #[serde(default)]
    data: Vec<RawUserRow>,
}

#[derive(Debug, Deserialize)]
struct RawUserRow {
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    username: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    friendly_name: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_flex")]
    user_thumb: Option<String>,
    #[serde(default, deserialize_with = "de_opt_bool_flex")]
    is_admin: Option<bool>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    last_seen: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    total_plays: Option<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_flex")]
    total_duration: Option<u64>,
}

#[async_trait]
impl ActivityMonitorClient for TautulliMonitorClient {
    async fn test_connection(&self) -> Result<MonitorConnectionTestResult> {
        let info: RawTautulliInfo = self.post_cmd("get_tautulli_info", &[]).await?;
        let server_name: String = self
            .post_cmd("get_server_friendly_name", &[])
            .await
            .unwrap_or_else(|_| "Tautulli".to_string());
        Ok(MonitorConnectionTestResult {
            server_name,
            server_version: info
                .tautulli_version
                .unwrap_or_else(|| "unknown".to_string()),
            servers: Vec::new(),
        })
    }

    async fn get_streams(&self, _server_id: Option<&str>) -> Result<StreamsSnapshot> {
        let raw: RawActivity = self.post_cmd("get_activity", &[]).await?;
        let streams: Vec<ActiveStreamItem> = raw
            .sessions
            .into_iter()
            .map(|s| {
                let title = s.title.clone().unwrap_or_default();
                let full_title = s.full_title.unwrap_or_else(|| {
                    format_episode_full_title(
                        s.grandparent_title.as_deref(),
                        s.parent_media_index,
                        s.media_index,
                        &title,
                    )
                });
                let td_raw = s.transcode_decision.as_deref().unwrap_or("");
                let is_tc = td_raw.eq_ignore_ascii_case("transcode");
                let decision = normalize_transcode_decision(
                    is_tc,
                    s.video_decision.as_deref().or(Some(td_raw)),
                    s.audio_decision.as_deref(),
                );
                let progress_pct = s
                    .progress_percent
                    .map(|p| p.min(100) as u8)
                    .unwrap_or_else(|| compute_progress_percent(s.view_offset, s.duration));
                let stream_id = s
                    .session_key
                    .or(s.session_id)
                    .unwrap_or_default();
                ActiveStreamItem {
                    stream_id,
                    server_id: None,
                    server_name: None,
                    username: s
                        .friendly_name
                        .or(s.user)
                        .unwrap_or_else(|| "Unknown".to_string()),
                    user_avatar_path: s.user_thumb,
                    title,
                    full_title,
                    media_type: s.media_type.unwrap_or_else(|| "unknown".to_string()),
                    show_title: s.grandparent_title,
                    season_number: s.parent_media_index,
                    episode_number: s.media_index,
                    year: s.year,
                    thumb_path: s.thumb,
                    state: s.state.unwrap_or_else(|| "playing".to_string()),
                    progress_percent: progress_pct,
                    progress_ms: s.view_offset,
                    duration_ms: s.duration,
                    started_at: None,
                    is_transcode: decision == "transcode",
                    transcode_decision: decision,
                    video_decision: s.video_decision,
                    audio_decision: s.audio_decision,
                    bitrate_kbps: s.bandwidth.or(s.bitrate),
                    resolution: s.video_full_resolution,
                    video_codec: s.video_codec,
                    audio_codec: s.audio_codec,
                    audio_channels: s.audio_channels,
                    stream_video_codec: s.stream_video_codec,
                    stream_audio_codec: s.stream_audio_codec,
                    player: s.player,
                    platform: s.platform,
                    device: s.device,
                    product: s.product,
                    ip_address: s.ip_address,
                    location: s.location,
                    is_local: s.local,
                }
            })
            .collect();

        Ok(StreamsSnapshot {
            summary: StreamsSummary {
                total: raw.stream_count.unwrap_or(streams.len() as u64) as u32,
                direct_play: raw.stream_count_direct_play.unwrap_or(0) as u32,
                direct_stream: raw.stream_count_direct_stream.unwrap_or(0) as u32,
                transcode: raw.stream_count_transcode.unwrap_or(0) as u32,
                total_bandwidth_kbps: raw.total_bandwidth.unwrap_or(0),
                lan_bandwidth_kbps: raw.lan_bandwidth.unwrap_or(0),
                wan_bandwidth_kbps: raw.wan_bandwidth.unwrap_or(0),
            },
            streams,
            servers: Vec::new(),
        })
    }

    async fn terminate_stream(&self, req: &TerminateStreamRequest) -> Result<TerminateStreamResult> {
        let stream_id = validate_stream_id(&req.stream_id)?;
        let mut params = Vec::new();
        if stream_id.chars().all(|c| c.is_ascii_digit()) {
            params.push(("session_key", stream_id));
        } else {
            params.push(("session_id", stream_id));
        }
        if let Some(msg) = req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("message", msg.to_string()));
        }

        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await?;
        let url = format!("{}/api/v2", self.base_url);
        let key_hdr = self.api_key_header()?;
        let form = self.build_form("terminate_session", &params);

        // Non-idempotent termination: pace with rate limit only, never auto-retry on 5xx.
        self.resilience
            .acquire_rate_limit(&self.breaker_key, MONITOR_RATE_LIMIT_RPS)
            .await;
        let res = client
            .post(&url)
            .header("X-Api-Key", key_hdr)
            .form(&form)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&e.without_url().to_string())))?;

        let status = res.status();
        if !status.is_success() {
            let err = ClassifiedHttpError::from_status_and_headers(
                status,
                res.headers(),
                format!("Tautulli terminate_session returned HTTP {status}"),
            );
            return Err(anyhow::anyhow!("{}", self.scrub(&err.to_string())));
        }
        let env: RawEnvelope = read_limited_json(res, MAX_MONITOR_JSON_BYTES)
            .await
            .map_err(|e| anyhow::anyhow!("{}", self.scrub(&e.to_string())))?;
        let success = env.response.result.eq_ignore_ascii_case("success");
        let msg = env.response.message.map(|m| self.scrub(&m));
        if !success {
            let reason = msg.unwrap_or_else(|| "unknown error".to_string());
            bail!("Tautulli terminate_session failed: {reason}");
        }
        Ok(TerminateStreamResult {
            success: true,
            message: msg,
            termination_log_id: None,
        })
    }

    async fn get_history(&self, query: &HistoryQuery) -> Result<HistoryPage> {
        let page = query.page.max(1);
        let page_size = query.page_size.clamp(1, 100);
        let start = (page - 1).saturating_mul(page_size);
        let mut params = vec![
            ("start", start.to_string()),
            ("length", page_size.to_string()),
            ("order_column", "date".to_string()),
            ("order_dir", "desc".to_string()),
        ];
        if let Some(mt) = query.media_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("media_type", mt.to_string()));
        }
        if let Some(u) = query.user.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("user", u.to_string()));
        }
        if let Some(s) = query.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("search", s.to_string()));
        }
        if let Some(d) = query
            .transcode_decision
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let tautulli_dec = match d {
                "direct_play" => "direct play",
                "direct_stream" => "copy",
                other => other,
            };
            params.push(("transcode_decision", tautulli_dec.to_string()));
        }

        let raw: RawHistoryData = self.post_cmd("get_history", &params).await?;
        let items: Vec<HistoryItem> = raw
            .data
            .into_iter()
            .map(|h| {
                let title = h.title.clone().unwrap_or_default();
                let full_title = h.full_title.unwrap_or_else(|| {
                    format_episode_full_title(
                        h.grandparent_title.as_deref(),
                        h.parent_media_index,
                        h.media_index,
                        &title,
                    )
                });
                let td_raw = h.transcode_decision.as_deref().unwrap_or("");
                let decision = normalize_transcode_decision(
                    td_raw.eq_ignore_ascii_case("transcode"),
                    Some(td_raw),
                    None,
                );
                HistoryItem {
                    id: h.row_id.or(h.id).unwrap_or_default(),
                    server_id: None,
                    server_name: None,
                    username: h
                        .friendly_name
                        .or(h.user)
                        .unwrap_or_else(|| "Unknown".to_string()),
                    user_avatar_path: None,
                    title,
                    full_title,
                    media_type: h.media_type.unwrap_or_else(|| "unknown".to_string()),
                    show_title: h.grandparent_title,
                    season_number: h.parent_media_index,
                    episode_number: h.media_index,
                    year: h.year,
                    thumb_path: h.thumb,
                    started_at: unix_to_rfc3339(h.started),
                    stopped_at: unix_to_rfc3339(h.stopped),
                    duration_secs: h.duration.unwrap_or(0),
                    watched: h.watched_status.unwrap_or(0) > 0
                        || h.percent_complete.unwrap_or(0) >= 85,
                    progress_percent: h.percent_complete.map(|p| p.min(100) as u8),
                    is_transcode: decision == "transcode",
                    transcode_decision: decision,
                    video_decision: None,
                    audio_decision: None,
                    bitrate_kbps: None,
                    resolution: None,
                    player: h.player,
                    platform: h.platform,
                    device: None,
                    ip_address: h.ip_address,
                    location: None,
                }
            })
            .collect();

        Ok(HistoryPage {
            total: raw
                .records_filtered
                .or(raw.records_total)
                .unwrap_or(items.len() as u64),
            page,
            page_size,
            items,
        })
    }

    async fn get_stats(&self, days: u32, _server_id: Option<&str>) -> Result<ActivityStatsSnapshot> {
        let clamped_days = days.clamp(1, 365);
        let range_str = clamped_days.to_string();
        let home_params = [
            ("time_range", range_str.clone()),
            ("stats_count", "5".to_string()),
        ];
        let range_params = [("time_range", range_str.clone())];
        let users_params = [("start", "0".to_string()), ("length", "1".to_string())];

        let (cards_res, st_graph_res, activity_res, users_meta_res) = tokio::join!(
            self.post_cmd::<Vec<RawStatCard>>("get_home_stats", &home_params),
            self.post_cmd::<RawGraphData>("get_plays_by_stream_type", &range_params),
            self.post_cmd::<RawActivity>("get_activity", &[]),
            self.post_cmd::<RawUsersTable>("get_users_table", &users_params),
        );
        // Propagate primary stats error so offline Tautulli or revoked keys return 502 instead of 200 zeros.
        let cards = cards_res?;

        let mut top_movies = Vec::new();
        let mut top_shows = Vec::new();
        let mut top_users = Vec::new();
        for card in cards {
            match card.stat_id.as_str() {
                "top_movies" => {
                    top_movies = card
                        .rows
                        .into_iter()
                        .map(|r| TopMediaItem {
                            title: r.title.unwrap_or_default(),
                            media_type: "movie".to_string(),
                            year: r.year,
                            plays: r.total_plays.unwrap_or(0),
                            duration_secs: r.total_duration.unwrap_or(0),
                            unique_users: None,
                            thumb_path: r.thumb,
                            tmdb_id: None,
                            imdb_id: None,
                            tvdb_id: None,
                        })
                        .collect();
                }
                "top_tv" => {
                    top_shows = card
                        .rows
                        .into_iter()
                        .map(|r| TopMediaItem {
                            title: r.title.unwrap_or_default(),
                            media_type: "episode".to_string(),
                            year: r.year,
                            plays: r.total_plays.unwrap_or(0),
                            duration_secs: r.total_duration.unwrap_or(0),
                            unique_users: None,
                            thumb_path: r.thumb,
                            tmdb_id: None,
                            imdb_id: None,
                            tvdb_id: None,
                        })
                        .collect();
                }
                "top_users" => {
                    top_users = card
                        .rows
                        .into_iter()
                        .map(|r| TopUserItem {
                            username: r.user.clone().unwrap_or_default(),
                            display_name: r.friendly_name.or(r.user),
                            plays: r.total_plays.unwrap_or(0),
                            duration_secs: r.total_duration.unwrap_or(0),
                            avatar_path: r.user_thumb,
                        })
                        .collect();
                }
                _ => {}
            }
        }

        let st_graph = st_graph_res.ok().filter(|g| !g.categories.is_empty());
        let plays_graph: Option<RawGraphData> = if st_graph.is_none() {
            self.post_cmd("get_plays_by_date", &range_params).await.ok()
        } else {
            None
        };

        let (mut direct_play_count, mut direct_stream_count, mut transcode_count) = (0u64, 0u64, 0u64);
        let mut trends = Vec::new();
        if let Some(g) = st_graph {
            for (idx, date) in g.categories.into_iter().enumerate() {
                let mut dp = 0u64;
                let mut ds = 0u64;
                let mut tr = 0u64;
                for s in &g.series {
                    let val = s.data.get(idx).copied().unwrap_or(0);
                    let name = s.name.to_ascii_lowercase();
                    if name.contains("transcode") {
                        tr = tr.saturating_add(val);
                    } else if name.contains("direct stream") {
                        ds = ds.saturating_add(val);
                    } else if name.contains("direct play") {
                        dp = dp.saturating_add(val);
                    }
                }
                direct_play_count = direct_play_count.saturating_add(dp);
                direct_stream_count = direct_stream_count.saturating_add(ds);
                transcode_count = transcode_count.saturating_add(tr);
                trends.push(ActivityTrendPoint {
                    date,
                    plays: dp + ds + tr,
                    direct_play: dp,
                    direct_stream: ds,
                    transcode: tr,
                });
            }
        } else if let Some(g) = plays_graph {
            for (idx, date) in g.categories.into_iter().enumerate() {
                let plays: u64 = g
                    .series
                    .iter()
                    .map(|s| s.data.get(idx).copied().unwrap_or(0))
                    .sum();
                trends.push(ActivityTrendPoint {
                    date,
                    plays,
                    direct_play: 0,
                    direct_stream: 0,
                    transcode: 0,
                });
            }
        }

        let activity = activity_res.ok();
        let active_streams = activity.and_then(|a| a.stream_count).unwrap_or(0) as u32;
        let users_meta = users_meta_res.ok();
        let total_sessions = direct_play_count + direct_stream_count + transcode_count;

        Ok(ActivityStatsSnapshot {
            days: clamped_days,
            active_streams,
            total_users: users_meta.and_then(|u| u.records_total).unwrap_or(0),
            total_sessions,
            today_plays: trends.last().map(|p| p.plays),
            watch_time_hours: None,
            recent_violations: None,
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
        let start = (page - 1).saturating_mul(page_size);
        let mut params = vec![
            ("start", start.to_string()),
            ("length", page_size.to_string()),
        ];
        if let Some(s) = query.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            params.push(("search", s.to_string()));
        }
        let raw: RawUsersTable = self.post_cmd("get_users_table", &params).await?;
        let items: Vec<MonitorUserItem> = raw
            .data
            .into_iter()
            .map(|u| MonitorUserItem {
                id: u.user_id.unwrap_or_default(),
                username: u.username.clone().unwrap_or_default(),
                display_name: u.friendly_name.or(u.username),
                avatar_path: u.user_thumb,
                role: Some(if u.is_admin.unwrap_or(false) {
                    "admin".to_string()
                } else {
                    "user".to_string()
                }),
                trust_score: None,
                total_violations: None,
                total_plays: u.total_plays.unwrap_or(0),
                total_duration_secs: u.total_duration,
                last_seen_at: unix_to_rfc3339(u.last_seen),
                server_name: None,
            })
            .collect();
        Ok(MonitorUserPage {
            total: raw
                .records_filtered
                .or(raw.records_total)
                .unwrap_or(items.len() as u64),
            page,
            page_size,
            items,
        })
    }

    async fn get_violations(&self, query: &MonitorViolationQuery) -> Result<MonitorViolationPage> {
        Ok(MonitorViolationPage {
            supported: false,
            items: Vec::new(),
            total: 0,
            page: query.page.max(1),
            page_size: query.page_size.clamp(1, 100),
        })
    }

    async fn fetch_artwork(&self, path: &str) -> Result<MonitorArtworkPayload> {
        let valid_path = validate_relative_artwork_path(path)
            .map_err(|e| ActivityMonitorArtworkError::InvalidPath(e.to_string()))?;
        let client = self
            .http
            .get_or_build_no_redirects(self.allow_insecure_tls, None)
            .await
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let url = format!("{}/api/v2", self.base_url);
        let key_hdr = self
            .api_key_header()
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let form = self.build_form(
            "pms_image_proxy",
            &[
                ("img", valid_path),
                ("width", "300".to_string()),
                ("fallback", "poster".to_string()),
            ],
        );
        let res = self
            .resilience
            .send_with_retry(&self.breaker_key, || {
                client
                    .post(&url)
                    .header("X-Api-Key", key_hdr.clone())
                    .form(&form)
            })
            .await
            .map_err(|e| ActivityMonitorArtworkError::Upstream(self.scrub(&e.to_string())))?;
        let status = res.status();
        if matches!(status, reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::GONE) {
            return Err(ActivityMonitorArtworkError::NotFound.into());
        }
        if !status.is_success() {
            return Err(ActivityMonitorArtworkError::Upstream(format!("HTTP {status}")).into());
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
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn make_client(base_url: &str) -> TautulliMonitorClient {
        TautulliMonitorClient::new(
            HttpClientFactory::new_default(),
            HttpResilience::new(),
            MonitorConnectionInfo {
                monitor_type: ActivityMonitorType::Tautulli,
                base_url: base_url.to_string(),
                api_token: SecretString::from("tautulli_secret_key_xyz".to_string()),
                allow_insecure_tls: false,
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn tautulli_endpoints_handle_stringified_numbers_and_terminate() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(header("X-Api-Key", "tautulli_secret_key_xyz"))
            .and(body_string_contains("cmd=get_tautulli_info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": { "tautulli_version": "v2.18.1" } }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_server_friendly_name"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": "Living Room Plex" }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_activity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": {
                        "stream_count": "1",
                        "stream_count_direct_play": "1",
                        "stream_count_direct_stream": 0,
                        "stream_count_transcode": "0",
                        "total_bandwidth": "4500",
                        "lan_bandwidth": "4500",
                        "wan_bandwidth": "0",
                        "sessions": [{
                            "session_key": "17",
                            "friendly_name": "Kevin",
                            "title": "Dune",
                            "media_type": "movie",
                            "year": "2021",
                            "progress_percent": "62",
                            "duration": "9300000",
                            "view_offset": "5766000",
                            "transcode_decision": "direct play",
                            "bandwidth": "4500",
                            "video_full_resolution": "4K",
                            "local": "1",
                            "ip_address": "10.0.0.5"
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=terminate_session"))
            .and(body_string_contains("session_key=17"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "message": null, "data": null }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_history"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": {
                        "recordsTotal": 1,
                        "recordsFiltered": 1,
                        "data": [{
                            "row_id": 99,
                            "started": 1700000000,
                            "stopped": 1700003600,
                            "duration": "3600",
                            "friendly_name": "Kevin",
                            "title": "Pilot",
                            "grandparent_title": "Severance",
                            "parent_media_index": "1",
                            "media_index": "1",
                            "media_type": "episode",
                            "percent_complete": "100",
                            "watched_status": 1,
                            "transcode_decision": "copy"
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_home_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": [
                        { "stat_id": "top_movies", "rows": [{ "title": "Dune", "year": 2021, "total_plays": "5", "total_duration": "18000" }] },
                        { "stat_id": "top_users", "rows": [{ "user": "kevin", "friendly_name": "Kevin", "total_plays": 12, "total_duration": 42000 }] }
                    ]
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_plays_by_stream_type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": {
                        "categories": ["2027-01-01"],
                        "series": [
                            { "name": "Direct Play", "data": [4] },
                            { "name": "Direct Stream", "data": [1] },
                            { "name": "Transcode", "data": [2] }
                        ]
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_users_table"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": {
                        "recordsTotal": 1,
                        "recordsFiltered": 1,
                        "data": [{
                            "user_id": 123, "username": "kevin", "friendly_name": "Kevin",
                            "is_admin": 1, "total_plays": "50", "total_duration": "120000"
                        }]
                    }
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=pms_image_proxy"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "image/png")
                    .set_body_bytes(b"\x89PNG".to_vec()),
            )
            .mount(&server)
            .await;

        let client = make_client(&server.uri());
        let info = client.test_connection().await.unwrap();
        assert_eq!(info.server_name, "Living Room Plex");
        assert_eq!(info.server_version, "v2.18.1");

        let streams = client.get_streams(None).await.unwrap();
        assert_eq!(streams.summary.total, 1);
        assert_eq!(streams.summary.total_bandwidth_kbps, 4500);
        assert_eq!(streams.streams[0].stream_id, "17");
        assert_eq!(streams.streams[0].progress_percent, 62);
        assert_eq!(streams.streams[0].is_local, Some(true));

        let term = client
            .terminate_stream(&TerminateStreamRequest {
                stream_id: "17".to_string(),
                reason: Some("Paused too long".to_string()),
            })
            .await
            .unwrap();
        assert!(term.success);

        let hist = client
            .get_history(&HistoryQuery {
                page: 1,
                page_size: 25,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(hist.items[0].full_title, "Severance - S01E01 - Pilot");
        assert_eq!(hist.items[0].transcode_decision, "direct_stream");
        assert!(hist.items[0].watched);

        let stats = client.get_stats(30, None).await.unwrap();
        assert_eq!(stats.top_movies.len(), 1);
        assert_eq!(stats.direct_play_count, 4);
        assert_eq!(stats.transcode_count, 2);
        assert_eq!(stats.total_users, 1);

        let users = client.get_users(&MonitorUserQuery::default()).await.unwrap();
        assert_eq!(users.items[0].role.as_deref(), Some("admin"));
        assert_eq!(users.items[0].total_plays, 50);

        let viol = client
            .get_violations(&MonitorViolationQuery::default())
            .await
            .unwrap();
        assert!(!viol.supported);
        assert!(viol.items.is_empty());

        let art = client
            .fetch_artwork("/library/metadata/123/thumb/456")
            .await
            .unwrap();
        assert_eq!(art.content_type, "image/png");
    }

    #[tokio::test]
    async fn tautulli_error_envelope_redacts_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "error",
                    "message": "Invalid key tautulli_secret_key_xyz"
                }
            })))
            .mount(&server)
            .await;
        let client = make_client(&server.uri());
        let err = client.test_connection().await.unwrap_err().to_string();
        assert!(!err.contains("tautulli_secret_key_xyz"));
        assert!(err.contains("[REDACTED]"));

        // terminate_stream must fail on result=error (not return Ok(success=false))
        let term_err = client
            .terminate_stream(&TerminateStreamRequest {
                stream_id: "17".to_string(),
                reason: None,
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(!term_err.contains("tautulli_secret_key_xyz"));
        assert!(term_err.contains("[REDACTED]"));

        // get_stats must propagate get_home_stats error instead of returning all zeros
        assert!(client.get_stats(30, None).await.is_err());
    }

    #[tokio::test]
    async fn tautulli_get_stats_falls_back_to_plays_by_date() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_home_stats"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": [] }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_plays_by_stream_type"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": { "categories": [], "series": [] } }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_plays_by_date"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": {
                    "result": "success",
                    "data": {
                        "categories": ["2027-01-01"],
                        "series": [{ "name": "Movies", "data": [9] }]
                    }
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_activity"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": { "stream_count": 0 } }
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v2"))
            .and(body_string_contains("cmd=get_users_table"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "response": { "result": "success", "data": { "recordsTotal": 0, "data": [] } }
            })))
            .mount(&server)
            .await;

        let client = make_client(&server.uri());
        let stats = client.get_stats(7, None).await.unwrap();
        assert_eq!(stats.trends.len(), 1);
        assert_eq!(stats.trends[0].plays, 9);
    }
}
