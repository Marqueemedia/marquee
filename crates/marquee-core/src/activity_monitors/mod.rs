//! Core service root for pluggable streaming activity monitors (Tracearr and Tautulli).
//!
//! Owns [`ActivityMonitorService`] construction, `get_connection_info` (decrypting per-row AAD
//! API tokens outside write transactions), and re-exports `service`, `live`, and `types`.
//! Does *not* own HTTP routes (`marquee-server`) or upstream REST/RPC quirks
//! (`marquee-integrations::activity_monitors`).
//! Invariants: strictly Core Kernel (zero sidecar imports); zero DB write transactions held
//! across outbound HTTP calls; all tokens encrypted with ChaCha20-Poly1305 per-row AAD.

mod live;
mod service;
mod types;

use std::str::FromStr;
use std::sync::Arc;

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

pub use self::types::{
    ActivityMonitorStatusItem, ActivityMonitorView, ActivityStatusView, AggregatedStreamsView,
    MonitorLiveError, MonitorServerEntry, MonitorStreamEntry, SaveActivityMonitorInput,
    TerminateMonitorStreamInput, aad_activity_monitor_token,
};

/// Instance-owned service managing configured Tracearr and Tautulli monitors and delegating
/// live streams, stream termination, history, stats, users, violations, and artwork queries.
#[derive(Clone)]
pub struct ActivityMonitorService {
    pub(super) db: DbPools,
    pub(super) secret_key: Arc<SecretKey>,
    pub(super) http: HttpClientFactory,
    pub(super) http_resilience: HttpResilience,
}

impl ActivityMonitorService {
    pub fn new(
        db: DbPools,
        secret_key: Arc<SecretKey>,
        http: HttpClientFactory,
        http_resilience: HttpResilience,
    ) -> Self {
        Self {
            db,
            secret_key,
            http,
            http_resilience,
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
