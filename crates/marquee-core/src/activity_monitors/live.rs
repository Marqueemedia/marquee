//! Live streaming activity queries, stream termination, and artwork proxying.
//!
//! Owns `get_streams`, `terminate_stream`, `get_history`, `get_stats`, `get_users`,
//! `get_violations`, and `fetch_artwork` on [`ActivityMonitorService`].
//! Does *not* own monitor CRUD or connection tests (`service.rs`).
//! Invariants: zero DB write transactions held across external HTTP; `ip_address` is redacted
//! unless `include_ip` is set (`queue.manage` or `system.audit`); stream terminations write an
//! `audit_logs` entry with `provider = monitor_type.as_str()` (`VARCHAR(32)`).

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use futures::future::join_all;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;

use marquee_db::entities::activity_monitors;
use marquee_domain::{ActivityMonitorId, ActivityMonitorType, UserId};
use marquee_integrations::activity_monitors::{
    ActivityMonitorArtworkError, ActivityStatsSnapshot, HistoryQuery, MonitorArtworkPayload,
    MonitorUserPage, MonitorUserQuery, MonitorViolationPage, MonitorViolationQuery, StreamsSummary,
    TerminateStreamRequest, TerminateStreamResult, activity_monitor_capabilities,
    build_activity_monitor_client, validate_relative_artwork_path, validate_stream_id,
};
use marquee_integrations::http::redact_secrets_in_text;

use crate::auth::{AuditContext, AuthPrincipal, record_audit_tx};
use crate::error::CoreError;

use super::enrichment::{
    MediaLookupKey, resolve_allowed_usernames_for_user, resolve_media_links,
};
use super::types::{
    ActivitySummaryView, AggregatedStreamsView, EnrichedHistoryItem, EnrichedHistoryPage,
    MonitorLiveError, MonitorServerEntry, MonitorStreamEntry, TerminateMonitorStreamInput,
};
use super::{ActivityFingerprint, ActivityMonitorService, CachedActivitySummary};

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
        let monitor_count = rows.len() as u64;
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
        let mut ok_count = 0u64;

        for res in results {
            match res {
                Ok((mid, mname, mtype, snap)) => {
                    ok_count += 1;
                    let server_type_by_id: HashMap<String, String> = snap
                        .servers
                        .iter()
                        .map(|s| (s.id.clone(), s.server_type.to_ascii_lowercase()))
                        .collect();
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
                        let media_server_type = match mtype {
                            ActivityMonitorType::Tautulli => Some("plex".to_string()),
                            ActivityMonitorType::Tracearr => st
                                .server_id
                                .as_deref()
                                .and_then(|sid| server_type_by_id.get(sid))
                                .cloned(),
                        };
                        let position_secs = st.progress_ms.map(|ms| ms / 1000);
                        let duration_secs = st.duration_ms.map(|ms| ms / 1000);
                        streams.push(MonitorStreamEntry {
                            monitor_id: mid,
                            monitor_name: mname.clone(),
                            monitor_type: mtype,
                            media_server_type,
                            position_secs,
                            duration_secs,
                            media_item_id: None,
                            tmdb_id: None,
                            poster_url: None,
                            user_avatar_url: None,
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

        // Batch-resolve local library cross-links and safe Marquee-relative artwork URLs.
        if !streams.is_empty() {
            let mids: Vec<ActivityMonitorId> = streams.iter().map(|s| s.monitor_id).collect();
            let keys: Vec<MediaLookupKey> = streams
                .iter()
                .map(|s| MediaLookupKey {
                    title: s.stream.title.clone(),
                    show_title: s.stream.show_title.clone(),
                    media_type: s.stream.media_type.clone(),
                    year: s.stream.year,
                    thumb_path: s.stream.thumb_path.clone(),
                    user_avatar_path: s.stream.user_avatar_path.clone(),
                })
                .collect();
            let links = resolve_media_links(self, &mids, &keys).await;
            for (entry, link) in streams.iter_mut().zip(links) {
                entry.media_item_id = link.media_item_id;
                entry.tmdb_id = link.tmdb_id;
                entry.poster_url = link.poster_url;
                entry.user_avatar_url = link.user_avatar_url;
            }
        }

        // Update summary cache & emit `activity.updated` only when ALL monitors succeeded so a
        // single unreachable monitor never zeros out another monitor's active streams or flaps SSE.
        if monitor_id.is_none() && server_id.is_none() && ok_count > 0 && errors.is_empty() {
            let cached_val = CachedActivitySummary {
                active_streams_count: u64::from(summary.total),
                direct_play_count: u64::from(summary.direct_play),
                direct_stream_count: u64::from(summary.direct_stream),
                transcode_count: u64::from(summary.transcode),
                total_bandwidth_kbps: summary.total_bandwidth_kbps,
                lan_bandwidth_kbps: summary.lan_bandwidth_kbps,
                wan_bandwidth_kbps: summary.wan_bandwidth_kbps,
            };
            if let Ok(mut guard) = self.last_summary.lock() {
                *guard = Some(cached_val.clone());
            }
            self.summary_cache.insert((), cached_val).await;
            let mut fp_streams: Vec<(i64, String, String, String)> = streams
                .iter()
                .map(|s| {
                    (
                        s.monitor_id.as_i64(),
                        s.stream.stream_id.clone(),
                        s.stream.state.clone(),
                        s.stream.transcode_decision.clone(),
                    )
                })
                .collect();
            fp_streams.sort();
            self.emit_activity_updated_if_changed(
                ActivityFingerprint {
                    monitor_count,
                    streams: fp_streams,
                },
                summary.total,
                summary.transcode,
                summary.total_bandwidth_kbps,
            );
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

        self.invalidate_summary_cache().await;
        if let Ok(st) = self.status().await {
            self.emit_activity_updated_force(0, 0, 0, st.monitor_count);
        }

        Ok(result)
    }

    /// Returns cached/bounded live activity summary for dashboard badges and mobile widgets.
    pub async fn get_summary(&self, include_moderation: bool) -> Result<ActivitySummaryView, CoreError> {
        let status = self.status().await?;
        if !status.enabled || status.monitor_count == 0 {
            return Ok(ActivitySummaryView::default());
        }
        let cached = self
            .summary_cache
            .try_get_with((), async {
                let view = tokio::time::timeout(
                    Duration::from_secs(3),
                    self.get_streams(None, None, false),
                )
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
                if !view.errors.is_empty() {
                    return Err(());
                }
                let val = CachedActivitySummary {
                    active_streams_count: u64::from(view.summary.total),
                    direct_play_count: u64::from(view.summary.direct_play),
                    direct_stream_count: u64::from(view.summary.direct_stream),
                    transcode_count: u64::from(view.summary.transcode),
                    total_bandwidth_kbps: view.summary.total_bandwidth_kbps,
                    lan_bandwidth_kbps: view.summary.lan_bandwidth_kbps,
                    wan_bandwidth_kbps: view.summary.wan_bandwidth_kbps,
                };
                if let Ok(mut guard) = self.last_summary.lock() {
                    *guard = Some(val.clone());
                }
                Ok::<_, ()>(val)
            })
            .await
            .ok();

        let violations_monitor_id = status
            .monitors
            .iter()
            .find(|m| m.capabilities.supports_violations)
            .map(|m| m.id);
        let recent_violations_count = if include_moderation
            && let Some(vid) = violations_monitor_id
        {
            self.violations_cache
                .try_get_with(vid.as_i64(), async {
                    let res = tokio::time::timeout(
                        Duration::from_secs(2),
                        self.get_stats(Some(vid), 7, None, true),
                    )
                    .await;
                    match res {
                        Ok(Ok((_, stats))) => Ok::<_, ()>(stats.recent_violations),
                        _ => Err(()),
                    }
                })
                .await
                .ok()
                .flatten()
        } else {
            None
        };

        match cached {
            Some(c) => Ok(ActivitySummaryView {
                enabled: true,
                monitor_count: status.monitor_count,
                active_streams_count: c.active_streams_count,
                direct_play_count: c.direct_play_count,
                direct_stream_count: c.direct_stream_count,
                transcode_count: c.transcode_count,
                total_bandwidth_kbps: c.total_bandwidth_kbps,
                lan_bandwidth_kbps: c.lan_bandwidth_kbps,
                wan_bandwidth_kbps: c.wan_bandwidth_kbps,
                recent_violations_count,
            }),
            None => Ok(ActivitySummaryView {
                enabled: true,
                monitor_count: status.monitor_count,
                recent_violations_count,
                ..Default::default()
            }),
        }
    }

    /// Best-effort cached `(active_streams_count, transcode_count)` for `GET /api/v1/mobile/home`.
    /// Returns `None` immediately without outbound HTTP when no monitor is enabled.
    pub async fn cached_stream_counts(&self) -> Option<(u64, u64)> {
        if !self.has_enabled_monitor().await.ok()? {
            return None;
        }
        let cached = self
            .summary_cache
            .try_get_with((), async {
                let view = tokio::time::timeout(
                    Duration::from_secs(2),
                    self.get_streams(None, None, false),
                )
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
                if !view.errors.is_empty() {
                    return Err(());
                }
                let val = CachedActivitySummary {
                    active_streams_count: u64::from(view.summary.total),
                    direct_play_count: u64::from(view.summary.direct_play),
                    direct_stream_count: u64::from(view.summary.direct_stream),
                    transcode_count: u64::from(view.summary.transcode),
                    total_bandwidth_kbps: view.summary.total_bandwidth_kbps,
                    lan_bandwidth_kbps: view.summary.lan_bandwidth_kbps,
                    wan_bandwidth_kbps: view.summary.wan_bandwidth_kbps,
                };
                if let Ok(mut guard) = self.last_summary.lock() {
                    *guard = Some(val.clone());
                }
                Ok::<_, ()>(val)
            })
            .await
            .ok()?;
        Some((cached.active_streams_count, cached.transcode_count))
    }

    pub async fn get_history(
        &self,
        monitor_id: Option<ActivityMonitorId>,
        mut query: HistoryQuery,
        include_ip: bool,
        mine_for: Option<&AuthPrincipal>,
    ) -> Result<EnrichedHistoryPage, CoreError> {
        let row = self.select_monitor_row(monitor_id, false).await?;
        let mid = ActivityMonitorId::new(row.id);
        let mtype = ActivityMonitorType::from_str(&row.monitor_type).map_err(|_| {
            CoreError::validation(
                format!("Unsupported activity monitor type '{}'", row.monitor_type),
                Some("monitor_id"),
            )
        })?;
        let allowed_usernames = if let Some(principal) = mine_for {
            let Some((query_user, allowed)) =
                resolve_allowed_usernames_for_user(self.db.read().conn(), principal).await?
            else {
                // Caller has no verified Plex/Jellyfin/Silo identity linked — fail closed.
                return Ok(EnrichedHistoryPage {
                    monitor_id: mid,
                    monitor_type: mtype,
                    items: Vec::new(),
                    total: 0,
                    page: query.page.max(1),
                    page_size: query.page_size.max(1),
                    has_more: false,
                });
            };
            query.user = query_user;
            Some(allowed)
        } else {
            None
        };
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

        let raw_len = page.items.len();
        let total = page.total;
        if let Some(ref allowed) = allowed_usernames {
            page.items
                .retain(|it| allowed.contains(&it.username.trim().to_ascii_lowercase()));
        }
        let upstream_has_more =
            (page.page as u64).saturating_mul(page.page_size.max(1) as u64) < total;
        let filtered_has_more = if allowed_usernames.is_some() {
            upstream_has_more || (page.page_size > 0 && raw_len >= page.page_size as usize)
        } else {
            upstream_has_more
        };
        if !include_ip {
            for item in &mut page.items {
                item.ip_address = None;
            }
        }

        let mids = vec![mid; page.items.len()];
        let keys: Vec<MediaLookupKey> = page
            .items
            .iter()
            .map(|it| MediaLookupKey {
                title: it.title.clone(),
                show_title: it.show_title.clone(),
                media_type: it.media_type.clone(),
                year: it.year,
                thumb_path: it.thumb_path.clone(),
                user_avatar_path: it.user_avatar_path.clone(),
            })
            .collect();
        let links = resolve_media_links(self, &mids, &keys).await;
        let items: Vec<EnrichedHistoryItem> = page
            .items
            .into_iter()
            .zip(links)
            .map(|(item, link)| EnrichedHistoryItem {
                monitor_type: mtype,
                media_item_id: link.media_item_id,
                tmdb_id: link.tmdb_id,
                poster_url: link.poster_url,
                user_avatar_url: link.user_avatar_url,
                item,
            })
            .collect();

        Ok(EnrichedHistoryPage {
            monitor_id: mid,
            monitor_type: mtype,
            items,
            total,
            page: page.page,
            page_size: page.page_size,
            has_more: filtered_has_more,
        })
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
