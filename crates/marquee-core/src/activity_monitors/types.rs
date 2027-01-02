//! Shared DTOs, input structs, and canonical AAD helper for `activity_monitors`.
//!
//! Owns [`ActivityMonitorView`], [`SaveActivityMonitorInput`], [`ActivityStatusView`],
//! [`AggregatedStreamsView`], [`TerminateMonitorStreamInput`], and
//! [`aad_activity_monitor_token`]. Does *not* own DB mutations (`service.rs`) or HTTP calls (`live.rs`).
//! Invariants: secret API tokens are wrapped in `SecretString` and redacted in `Debug`.

use std::fmt;

use chrono::{DateTime, Utc};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use marquee_domain::{ActivityMonitorId, ActivityMonitorType, MediaItemId};
use marquee_integrations::activity_monitors::{
    ActiveStreamItem, ActivityMonitorCapabilities, HistoryItem, MonitorServerSummary,
    StreamsSummary,
};
use marquee_integrations::http::redact_url_secrets;

/// Canonical per-row ChaCha20-Poly1305 AAD for `activity_monitors.api_token_enc`.
pub fn aad_activity_monitor_token(id: i64) -> Vec<u8> {
    format!("activity_monitors:{id}:api_token").into_bytes()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityMonitorView {
    pub id: ActivityMonitorId,
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub capabilities: ActivityMonitorCapabilities,
    pub base_url: String,
    pub has_api_token: bool,
    pub allow_insecure_tls: bool,
    pub enabled: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    pub last_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct SaveActivityMonitorInput {
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub base_url: String,
    pub api_token: Option<SecretString>,
    pub allow_insecure_tls: bool,
    pub enabled: bool,
}

impl fmt::Debug for SaveActivityMonitorInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveActivityMonitorInput")
            .field("name", &self.name)
            .field("monitor_type", &self.monitor_type)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("api_token", &self.api_token.as_ref().map(|_| "[REDACTED]"))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityMonitorStatusItem {
    pub id: ActivityMonitorId,
    pub name: String,
    pub monitor_type: ActivityMonitorType,
    pub capabilities: ActivityMonitorCapabilities,
    pub server_name: Option<String>,
    pub last_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityStatusView {
    pub enabled: bool,
    pub monitor_count: u64,
    pub monitors: Vec<ActivityMonitorStatusItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorStreamEntry {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    pub monitor_type: ActivityMonitorType,
    pub media_server_type: Option<String>,
    pub position_secs: Option<u64>,
    pub duration_secs: Option<u64>,
    pub media_item_id: Option<MediaItemId>,
    pub tmdb_id: Option<i32>,
    pub poster_url: Option<String>,
    pub user_avatar_url: Option<String>,
    #[serde(flatten)]
    pub stream: ActiveStreamItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedHistoryItem {
    pub monitor_type: ActivityMonitorType,
    pub media_item_id: Option<MediaItemId>,
    pub tmdb_id: Option<i32>,
    pub poster_url: Option<String>,
    pub user_avatar_url: Option<String>,
    #[serde(flatten)]
    pub item: HistoryItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrichedHistoryPage {
    pub monitor_id: ActivityMonitorId,
    pub monitor_type: ActivityMonitorType,
    pub items: Vec<EnrichedHistoryItem>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub has_more: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActivitySummaryView {
    pub enabled: bool,
    pub monitor_count: u64,
    pub active_streams_count: u64,
    pub direct_play_count: u64,
    pub direct_stream_count: u64,
    pub transcode_count: u64,
    pub total_bandwidth_kbps: u64,
    pub lan_bandwidth_kbps: u64,
    pub wan_bandwidth_kbps: u64,
    pub recent_violations_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorServerEntry {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    #[serde(flatten)]
    pub server: MonitorServerSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorLiveError {
    pub monitor_id: ActivityMonitorId,
    pub monitor_name: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregatedStreamsView {
    pub summary: StreamsSummary,
    pub streams: Vec<MonitorStreamEntry>,
    pub servers: Vec<MonitorServerEntry>,
    pub errors: Vec<MonitorLiveError>,
}

#[derive(Debug, Clone)]
pub struct TerminateMonitorStreamInput {
    pub monitor_id: ActivityMonitorId,
    pub stream_id: String,
    pub reason: Option<String>,
}
