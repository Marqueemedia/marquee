//! Core service root for pluggable streaming activity monitors (Tracearr and Tautulli).
//!
//! Owns [`ActivityMonitorService`] construction, `get_connection_info` (decrypting per-row AAD
//! API tokens outside write transactions), and re-exports `service`, `live`, and `types`.
//! Does *not* own HTTP routes (`marquee-server`) or upstream REST/RPC quirks
//! (`marquee-integrations::activity_monitors`).
//! Invariants: strictly Core Kernel (zero sidecar imports); zero DB write transactions held
//! across outbound HTTP calls; all tokens encrypted with ChaCha20-Poly1305 per-row AAD.

mod enrichment;
mod live;
mod service;
mod types;

use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use moka::future::Cache;
use sea_orm::EntityTrait;
use secrecy::SecretString;

use marquee_db::DbPools;
use marquee_db::entities::activity_monitors;
use marquee_domain::{ActivityMonitorId, ActivityMonitorType};
use marquee_integrations::activity_monitors::MonitorConnectionInfo;
use marquee_integrations::http::HttpClientFactory;
use marquee_integrations::resilience::HttpResilience;

use crate::crypto::SecretKey;
use crate::error::CoreError;
use crate::events::{DomainEvent, EventBus};

pub use self::types::{
    ActivityMonitorStatusItem, ActivityMonitorView, ActivityStatusView, ActivitySummaryView,
    AggregatedStreamsView, EnrichedHistoryItem, EnrichedHistoryPage, MonitorLiveError,
    MonitorServerEntry, MonitorStreamEntry, SaveActivityMonitorInput, TerminateMonitorStreamInput,
    aad_activity_monitor_token,
};

const ARTWORK_HMAC_DOMAIN: &[u8] = b"marquee:activity_monitor_artwork:v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ActivityFingerprint {
    pub monitor_count: u64,
    pub streams: Vec<(i64, String, String, String)>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedActivitySummary {
    pub active_streams_count: u64,
    pub direct_play_count: u64,
    pub direct_stream_count: u64,
    pub transcode_count: u64,
    pub total_bandwidth_kbps: u64,
    pub lan_bandwidth_kbps: u64,
    pub wan_bandwidth_kbps: u64,
}

/// Instance-owned service managing configured Tracearr and Tautulli monitors and delegating
/// live streams, stream termination, history, stats, users, violations, and artwork queries.
#[derive(Clone)]
pub struct ActivityMonitorService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
    pub(super) events: Option<EventBus>,
    pub(super) summary_cache: Cache<(), CachedActivitySummary>,
    pub(super) violations_cache: Cache<i64, Option<u64>>,
    pub(super) last_summary: Arc<Mutex<Option<CachedActivitySummary>>>,
    pub(super) last_fingerprint: Arc<Mutex<Option<ActivityFingerprint>>>,
}

impl ActivityMonitorService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        http: HttpClientFactory,
        http_resilience: HttpResilience,
    ) -> Self {
        let summary_cache = Cache::builder()
            .max_capacity(1)
            .time_to_live(Duration::from_secs(10))
            .build();
        let violations_cache = Cache::builder()
            .max_capacity(32)
            .time_to_live(Duration::from_secs(30))
            .build();
        Self {
            db,
            secret_key,
            http,
            http_resilience,
            events: None,
            summary_cache,
            violations_cache,
            last_summary: Arc::new(Mutex::new(None)),
            last_fingerprint: Arc::new(Mutex::new(None)),
        }
    }

    /// Attaches the instance-owned [`EventBus`] so stream state transitions and monitor CRUD
    /// emit `activity.updated` SSE events.
    pub fn with_events(mut self, events: EventBus) -> Self {
        self.events = Some(events);
        self
    }

    pub(super) async fn invalidate_summary_cache(&self) {
        self.summary_cache.invalidate(&()).await;
    }

    /// Computes a domain-separated HMAC signature binding `(monitor_id, valid_relative_path)`
    /// so `library.view` / `requests.create` callers can fetch only server-emitted artwork URLs.
    pub fn sign_artwork_path(&self, monitor_id: ActivityMonitorId, valid_path: &str) -> String {
        let payload = format!("{}:{valid_path}", monitor_id.as_i64());
        self.secret_key
            .derive_domain_hmac_hex(ARTWORK_HMAC_DOMAIN, payload.as_bytes())
    }

    /// Verifies an HMAC signature produced by [`Self::sign_artwork_path`] (supporting previous-key
    /// fallback during secret key rotation).
    pub fn verify_artwork_sig(
        &self,
        monitor_id: ActivityMonitorId,
        valid_path: &str,
        sig: &str,
    ) -> bool {
        let payload = format!("{}:{valid_path}", monitor_id.as_i64());
        self.secret_key
            .verify_domain_hmac_hex(ARTWORK_HMAC_DOMAIN, payload.as_bytes(), sig, 64)
    }

    pub(super) fn emit_activity_updated_if_changed(
        &self,
        fp: ActivityFingerprint,
        active_streams: u32,
        transcode_count: u32,
        total_bandwidth_kbps: u64,
    ) {
        let monitor_count = fp.monitor_count;
        let changed = {
            let mut guard = self
                .last_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if guard.as_ref() == Some(&fp) {
                false
            } else {
                *guard = Some(fp);
                true
            }
        };
        if changed && let Some(ref bus) = self.events {
            bus.publish(DomainEvent::ActivityUpdated {
                active_streams,
                transcode_count,
                total_bandwidth_kbps,
                monitor_count,
            });
        }
    }

    pub(super) fn emit_activity_updated_force(
        &self,
        active_streams: u32,
        transcode_count: u32,
        total_bandwidth_kbps: u64,
        monitor_count: u64,
    ) {
        let (eff_active, eff_transcode, eff_bw) = if monitor_count == 0 {
            if let Ok(mut guard) = self.last_summary.lock() {
                *guard = None;
            }
            (0, 0, 0)
        } else if active_streams == 0 && transcode_count == 0 && total_bandwidth_kbps == 0 {
            // Preserve last known counts instead of flashing synthetic zeros on SSE clients.
            let last = self
                .last_summary
                .lock()
                .ok()
                .and_then(|g| g.clone());
            match last {
                Some(c) => (
                    c.active_streams_count as u32,
                    c.transcode_count as u32,
                    c.total_bandwidth_kbps,
                ),
                None => (0, 0, 0),
            }
        } else {
            (active_streams, transcode_count, total_bandwidth_kbps)
        };
        {
            let mut guard = self
                .last_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        if let Some(ref bus) = self.events {
            bus.publish(DomainEvent::ActivityUpdated {
                active_streams: eff_active,
                transcode_count: eff_transcode,
                total_bandwidth_kbps: eff_bw,
                monitor_count,
            });
        }
    }

    pub(super) fn decrypt_token(&self, row_id: i64, ct: &str) -> Result<SecretString, CoreError> {
        let aad = aad_activity_monitor_token(row_id);
        Ok(self.secret_key.decrypt_with_aad(ct, &aad)?)
    }

    pub(super) fn row_to_conn(
        &self,
        row: &activity_monitors::Model,
    ) -> Result<MonitorConnectionInfo, CoreError> {
        let monitor_type = ActivityMonitorType::from_str(&row.monitor_type).map_err(|_| {
            CoreError::validation(
                format!("Unsupported activity monitor type '{}'", row.monitor_type),
                Some("monitor_type"),
            )
        })?;
        let api_token = self.decrypt_token(row.id, &row.api_token_enc)?;
        Ok(MonitorConnectionInfo {
            monitor_type,
            base_url: row.base_url.clone(),
            api_token,
            allow_insecure_tls: row.allow_insecure_tls,
        })
    }

    pub(super) async fn load_enabled_row(
        &self,
        id: ActivityMonitorId,
    ) -> Result<activity_monitors::Model, CoreError> {
        let row = activity_monitors::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Activity monitor {id} not found")))?;
        if !row.enabled {
            return Err(CoreError::validation(
                format!("Activity monitor '{id}' is disabled"),
                Some("monitor_id"),
            ));
        }
        Ok(row)
    }
}
