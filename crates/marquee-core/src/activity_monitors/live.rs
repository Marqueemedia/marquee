//! Live streaming activity queries, stream termination, and artwork proxying.
//!
//! Owns `get_streams`, `terminate_stream`, `get_history`, `get_stats`, `get_users`,
//! `get_violations`, and `fetch_artwork` on [`ActivityMonitorService`].
//! Does *not* own monitor CRUD or connection tests (`service.rs`).
//! Invariants: zero DB write transactions held across external HTTP; `ip_address` is redacted
//! unless `include_ip` is set (`queue.manage` or `system.audit`); stream terminations write an
//! `audit_logs` entry with `provider = monitor_type.as_str()` (`VARCHAR(32)`).

use std::str::FromStr;

use futures::future::join_all;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;

use marquee_db::entities::activity_monitors;
use marquee_domain::{ActivityMonitorId, ActivityMonitorType, UserId};
use marquee_integrations::activity_monitors::{
    ActivityMonitorArtworkError, ActivityStatsSnapshot, HistoryPage, HistoryQuery,
    MonitorArtworkPayload, MonitorUserPage, MonitorUserQuery, MonitorViolationPage,
    MonitorViolationQuery, StreamsSummary, TerminateStreamRequest, TerminateStreamResult,
    activity_monitor_capabilities, build_activity_monitor_client,
    validate_relative_artwork_path, validate_stream_id,
};
use marquee_integrations::http::redact_secrets_in_text;

use crate::auth::{AuditContext, record_audit_tx};
use crate::error::CoreError;

use super::ActivityMonitorService;
use super::types::{
    AggregatedStreamsView, MonitorLiveError, MonitorServerEntry, MonitorStreamEntry,
    TerminateMonitorStreamInput,
};

impl ActivityMonitorService {
    async fn select_monitor_row(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        prefer_violations: bool,
    ) -> Result<activity_monitors::Model, CoreError> {
        if let Some(id) = monitor_id {
            return self.load_enabled_row(id).await;
        }
        let rows = activity_monitors::Entity::find()
            .filter(activity_monitors::Column::Enabled.eq(true))
            .order_by_asc(activity_monitors::Column::Name)
            .order_by_asc(activity_monitors::Column::Id)
            .all(self.db.read().conn())
            .await?;
        if rows.is_empty() {
            return Err(CoreError::NotFound(
                "No enabled activity monitor configured".to_string(),
            ));
        }
        if prefer_violations
            && let Some(found) = rows.iter().find(|r| {
                ActivityMonitorType::from_str(&r.monitor_type)
                    .is_ok_and(|t| activity_monitor_capabilities(t).supports_violations)
            })
        {
            return Ok(found.clone());
        }
        Ok(rows.into_iter().next().expect("checked non-empty"))
    }

    /// Aggregates live streams across all enabled monitors (or a single requested monitor).
    /// Failures on individual monitors are captured in `errors` instead of failing the request.
    pub async fn get_streams(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        server_id: Option<&str>,
        include_ip: bool,
    ) -> Result<AggregatedStreamsView, CoreError> {
        let rows = match monitor_id {
            Some(id) => vec![self.load_enabled_row(id).await?],
            None => activity_monitors::Entity::find()
                .filter(activity_monitors::Column::Enabled.eq(true))
                .order_by_asc(activity_monitors::Column::Name)
                .order_by_asc(activity_monitors::Column::Id)
                .all(self.db.read().conn())
                .await?,
        };
        if rows.is_empty() {
            return Ok(AggregatedStreamsView {
                summary: StreamsSummary::default(),
                streams: Vec::new(),
                servers: Vec::new(),
                errors: Vec::new(),
            });
        }

        let srv_owned = server_id.map(str::to_string);
        let futs = rows.into_iter().map(|row| {
            let svc = self.clone();
            let srv = srv_owned.clone();
            async move {
                let mid = ActivityMonitorId::new(row.id);
                let mname = row.name.clone();
                let mtype = ActivityMonitorType::from_str(&row.monitor_type)
                    .map_err(|_| (mid, mname.clone(), "Unsupported monitor type".to_string()))?;
                let conn = svc
                    .row_to_conn(&row)
                    .map_err(|e| (mid, mname.clone(), redact_secrets_in_text(&e.to_string())))?;
                let client = build_activity_monitor_client(
                    svc.http.clone(),
                    svc.http_resilience.clone(),
                    conn,
                )
                .map_err(|e| (mid, mname.clone(), redact_secrets_in_text(&e.to_string())))?;
                client
                    .get_streams(srv.as_deref())
                    .await
                    .map(|snap| (mid, mname.clone(), mtype, snap))
                    .map_err(|e| (mid, mname, redact_secrets_in_text(&e.to_string())))
            }
        });

        let results = join_all(futs).await;
        let mut summary = StreamsSummary::default();
        let mut streams = Vec::new();
        let mut servers = Vec::new();
        let mut errors = Vec::new();

        for res in results {
            match res {
                Ok((mid, mname, mtype, snap)) => {
                    summary.total = summary.total.saturating_add(snap.summary.total);
                    summary.direct_play =
                        summary.direct_play.saturating_add(snap.summary.direct_play);
                    summary.direct_stream = summary
                        .direct_stream
                        .saturating_add(snap.summary.direct_stream);
                    summary.transcode = summary.transcode.saturating_add(snap.summary.transcode);
                    summary.total_bandwidth_kbps = summary
                        .total_bandwidth_kbps
                        .saturating_add(snap.summary.total_bandwidth_kbps);
                    summary.lan_bandwidth_kbps = summary
                        .lan_bandwidth_kbps
                        .saturating_add(snap.summary.lan_bandwidth_kbps);
                    summary.wan_bandwidth_kbps = summary
                        .wan_bandwidth_kbps
                        .saturating_add(snap.summary.wan_bandwidth_kbps);
                    for mut st in snap.streams {
                        if !include_ip {
                            st.ip_address = None;
                        }
                        streams.push(MonitorStreamEntry {
                            monitor_id: mid,
                            monitor_name: mname.clone(),
                            monitor_type: mtype,
                            stream: st,
                        });
                    }
                    for srv in snap.servers {
                        servers.push(MonitorServerEntry {
                            monitor_id: mid,
                            monitor_name: mname.clone(),
                            server: srv,
                        });
                    }
                }
                Err((mid, mname, error)) => {
                    errors.push(MonitorLiveError {
                        monitor_id: mid,
                        monitor_name: mname,
                        error,
                    });
                }
            }
        }

        Ok(AggregatedStreamsView {
            summary,
            streams,
            servers,
            errors,
        })
    }

    /// Terminates an active playback stream on the specified monitor and records an audit entry.
    pub async fn terminate_stream(
        &self,
        actor_user_id: Option<UserId>,
        audit: AuditContext,
        input: TerminateMonitorStreamInput,
    ) -> Result<TerminateStreamResult, CoreError> {
        let row = self.load_enabled_row(input.monitor_id).await?;
        let conn = self.row_to_conn(&row)?;
        let mtype = conn.monitor_type;
        if !activity_monitor_capabilities(mtype).supports_terminate_stream {
            return Err(CoreError::validation(
                "Selected monitor does not support stream termination",
                Some("monitor_id"),
            ));
        }
        let validated_stream_id = validate_stream_id(&input.stream_id)
            .map_err(|_| CoreError::validation("Invalid stream_id", Some("stream_id")))?;
        let validated_reason = match input.reason.as_deref() {
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else if trimmed.chars().count() > 500 || trimmed.chars().any(char::is_control) {
                    return Err(CoreError::validation(
                        "Termination reason must be <= 500 characters with no control characters",
                        Some("reason"),
                    ));
                } else {
                    Some(trimmed.to_string())
                }
            }
            None => None,
        };
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        let req = TerminateStreamRequest {
            stream_id: validated_stream_id.clone(),
            reason: validated_reason.clone(),
        };
        let result = client
            .terminate_stream(&req)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;

        let uid_str = actor_user_id.map(|u| u.to_string());
        let details = json!({
            "monitor_id": input.monitor_id.as_i64(),
            "stream_id": validated_stream_id,
            "reason": validated_reason,
            "success": result.success,
        });
        if let Err(err) = self
            .db
            .write_tx_retry(|tx| {
                let uid_str = uid_str.clone();
                let ip = audit.ip_address.clone();
                let ua = audit.user_agent.clone();
                let details = details.clone();
                Box::pin(async move {
                    record_audit_tx(
                        tx,
                        uid_str.as_deref(),
                        "activity.stream_terminated",
                        Some(mtype.as_str()),
                        ip.as_deref(),
                        ua.as_deref(),
                        Some(details),
                    )
                    .await
                })
            })
            .await
        {
            tracing::error!(
                error = %err,
                monitor_id = input.monitor_id.as_i64(),
                "Failed to write activity.stream_terminated audit entry"
            );
        }

        Ok(result)
    }

    pub async fn get_history(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        query: HistoryQuery,
        include_ip: bool,
    ) -> Result<(ActivityMonitorId, HistoryPage), CoreError> {
        let row = self.select_monitor_row(monitor_id, false).await?;
        let mid = ActivityMonitorId::new(row.id);
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        let mut page = client
            .get_history(&query)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        if !include_ip {
            for item in &mut page.items {
                item.ip_address = None;
            }
        }
        Ok((mid, page))
    }

    pub async fn get_stats(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        days: u32,
        server_id: Option<&str>,
        include_moderation: bool,
    ) -> Result<(ActivityMonitorId, ActivityStatsSnapshot), CoreError> {
        let row = self.select_monitor_row(monitor_id, false).await?;
        let mid = ActivityMonitorId::new(row.id);
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        let mut stats = client
            .get_stats(days, server_id)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        if !include_moderation {
            stats.recent_violations = None;
        }
        Ok((mid, stats))
    }

    pub async fn get_users(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        query: MonitorUserQuery,
        include_moderation: bool,
    ) -> Result<(ActivityMonitorId, MonitorUserPage), CoreError> {
        let row = self.select_monitor_row(monitor_id, false).await?;
        let mid = ActivityMonitorId::new(row.id);
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        let mut users = client
            .get_users(&query)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        if !include_moderation {
            for user in &mut users.items {
                user.trust_score = None;
                user.total_violations = None;
            }
        }
        Ok((mid, users))
    }

    pub async fn get_violations(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        query: MonitorViolationQuery,
    ) -> Result<(ActivityMonitorId, MonitorViolationPage), CoreError> {
        let row = self.select_monitor_row(monitor_id, true).await?;
        let mid = ActivityMonitorId::new(row.id);
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        let violations = client
            .get_violations(&query)
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))?;
        Ok((mid, violations))
    }

    pub async fn fetch_artwork(
        &self,
        monitor_id: ActivityMonitorId,
        path: &str,
    ) -> Result<MonitorArtworkPayload, CoreError> {
        validate_relative_artwork_path(path)
            .map_err(|_| CoreError::validation("Invalid artwork path", Some("path")))?;
        let row = self.load_enabled_row(monitor_id).await?;
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("monitor_id")))?;
        client.fetch_artwork(path).await.map_err(|e| {
            match e.downcast_ref::<ActivityMonitorArtworkError>() {
                Some(ActivityMonitorArtworkError::InvalidPath(_)) => {
                    CoreError::validation("Invalid artwork path", Some("path"))
                }
                Some(ActivityMonitorArtworkError::NotFound) => {
                    CoreError::NotFound("Monitor artwork not found".to_string())
                }
                _ => CoreError::External("Failed to fetch monitor artwork".to_string()),
            }
        })
    }
}
