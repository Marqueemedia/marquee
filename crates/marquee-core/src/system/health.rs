//! System health evaluation and deduplicated `health_issue` outbox notifications.
//!
//! Owns `SystemService::{health, check_health_and_notify}`. Does *not* own storage topology
//! mount comparison (`system::topology`) or diskspace probes (`system::mod`).
//! Invariants: `health()` is strictly read-only (`ReadDb`); `check_health_and_notify()` only
//! updates `last_health_fingerprint` *after* the outbox write transaction commits cleanly.

use std::path::Path;

use sea_orm::{ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde_json::json;
use sha2::{Digest, Sha256};

use marquee_db::entities::{
    download_clients, indexers, media_servers, outbox_events, remote_path_mappings, root_folders,
};
use marquee_domain::OutboxState;
use marquee_integrations::downloads::RemotePathMappingRule;
use marquee_integrations::http::redact_secrets_in_text;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::media_fs::{OUTBOX_TOPIC_NOTIFICATION_DISPATCH, load_media_management_config};
use crate::outbox::{OutboxDispatcher, OutboxEventInput};

use super::{HealthCheckItem, HealthSeverity, SystemService};

impl SystemService {
    pub async fn health(&self) -> Result<Vec<HealthCheckItem>, CoreError> {
        let conn = self.db.read().conn();
        let mut checks = Vec::new();

        // 0. SQLite network filesystem check (NFS/SMB/FUSE WAL hazard warning)
        if let Some(warning) = self.db.sqlite_network_fs_warning() {
            checks.push(HealthCheckItem {
                source: "DatabaseCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: warning.to_string(),
            });
        }

        // 1. Root folders accessibility (single-pass stat per folder)
        let folders = root_folders::Entity::find().all(conn).await?;
        let root_folder_paths: Vec<String> = folders.iter().map(|rf| rf.path.clone()).collect();
        if root_folder_paths.is_empty() {
            checks.push(HealthCheckItem {
                source: "RootFolderCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No root folders are configured yet.".to_string(),
            });
        } else {
            let folder_paths = root_folder_paths.clone();
            let missing_paths = tokio::task::spawn_blocking(move || {
                folder_paths
                    .into_iter()
                    .filter(|p| !std::fs::metadata(Path::new(p)).is_ok_and(|m| m.is_dir()))
                    .collect::<Vec<_>>()
            })
            .await
            .map_err(|e| {
                CoreError::Internal(anyhow::anyhow!("health folder check panicked: {e}"))
            })?;
            for missing in missing_paths {
                checks.push(HealthCheckItem {
                    source: "RootFolderCheck".to_string(),
                    severity: HealthSeverity::Error,
                    message: format!("Root folder '{missing}' is missing or inaccessible."),
                });
            }
        }

        // 2. Download clients & indexers
        let clients = download_clients::Entity::find()
            .filter(download_clients::Column::Enabled.eq(true))
            .all(conn)
            .await?;
        if clients.is_empty() {
            checks.push(HealthCheckItem {
                source: "DownloadClientCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No enabled download clients configured.".to_string(),
            });
        }
        for c in &clients {
            if let Some(ref err) = c.last_error {
                checks.push(HealthCheckItem {
                    source: "DownloadClientCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Download client '{}' reported an error: {}",
                        c.name,
                        redact_secrets_in_text(err)
                    ),
                });
            }
        }

        let enabled_indexers = indexers::Entity::find()
            .filter(indexers::Column::Enabled.eq(true))
            .all(conn)
            .await?;
        if enabled_indexers.is_empty() {
            checks.push(HealthCheckItem {
                source: "IndexerCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "No enabled indexers configured.".to_string(),
            });
        }
        for idx in &enabled_indexers {
            if let Some(ref err) = idx.last_error {
                checks.push(HealthCheckItem {
                    source: "IndexerCheck".to_string(),
                    severity: HealthSeverity::Warning,
                    message: format!(
                        "Indexer '{}' reported an error: {}",
                        idx.name,
                        redact_secrets_in_text(err)
                    ),
                });
            }
        }

        // 3. Media servers
        let failed_servers = media_servers::Entity::find()
            .filter(media_servers::Column::Enabled.eq(true))
            .filter(media_servers::Column::LastStatus.eq("error"))
            .all(conn)
            .await?;
        for srv in failed_servers {
            let err_msg = srv
                .last_error
                .as_deref()
                .map(redact_secrets_in_text)
                .unwrap_or_else(|| "unknown error".to_string());
            checks.push(HealthCheckItem {
                source: "MediaServerCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!("Media server '{}' last sync failed: {err_msg}", srv.name),
            });
        }

        // 4. Dead-lettered outbox events
        let dead_outbox = outbox_events::Entity::find()
            .filter(outbox_events::Column::State.eq(OutboxState::Dead.as_str()))
            .count(conn)
            .await?;
        if dead_outbox > 0 {
            checks.push(HealthCheckItem {
                source: "OutboxCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: format!("{dead_outbox} outbox event(s) are in dead-letter state."),
            });
        }

        // 5. Metadata provider (TMDB via relay or personal API key)
        let meta = self.settings.get_metadata().await?;
        if meta.tmdb_mode == "disabled" {
            checks.push(HealthCheckItem {
                source: "MetadataCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "TMDB metadata is disabled; enable the Marquee Metadata Relay or configure a TMDB API key.".to_string(),
            });
        }

        // 6. ffprobe availability
        if !self.is_ffprobe_available().await {
            checks.push(HealthCheckItem {
                source: "MediaInfoCheck".to_string(),
                severity: HealthSeverity::Warning,
                message: "ffprobe was not found in PATH; media inspection will be limited."
                    .to_string(),
            });
        }

        // 7. Non-destructive storage topology & hardlink-boundary diagnostics
        let media_cfg = load_media_management_config(&self.config).await?;
        let rpm_rows = remote_path_mappings::Entity::find()
            .order_by_asc(remote_path_mappings::Column::Id)
            .all(conn)
            .await?;
        let mapping_rules: Vec<RemotePathMappingRule> = rpm_rows
            .into_iter()
            .map(|r| RemotePathMappingRule {
                host: r.host,
                remote_path: r.remote_path,
                local_path: r.local_path,
            })
            .collect();
        let topology_checks = self
            .run_storage_topology_checks(
                &root_folder_paths,
                &clients,
                &mapping_rules,
                media_cfg.use_hardlinks,
            )
            .await?;
        checks.extend(topology_checks);

        // 8. Orphan /downloads storage hygiene threshold notice (non-destructive, cache-only)
        if let Some(ref cache) = self.orphan_report_cache {
            let auto_cfg = self.settings.get_automation().await?;
            if auto_cfg.orphan_health_threshold_gb > 0 {
                let threshold_bytes =
                    u64::try_from(auto_cfg.orphan_health_threshold_gb)
                        .unwrap_or(0)
                        .saturating_mul(1024 * 1024 * 1024);
                let report_opt = cache.read().await.clone();
                if let Some(report) = report_opt
                    && report.total_reclaimable_bytes >= threshold_bytes
                {
                    let gb = (report.total_reclaimable_bytes as f64) / (1024.0 * 1024.0 * 1024.0);
                    checks.push(HealthCheckItem {
                        source: "OrphanDownloadsCheck".to_string(),
                        severity: HealthSeverity::Warning,
                        message: format!(
                            "{gb:.1} GB of orphaned files detected in /downloads ({} item(s)) — review and clean under Settings → Downloads → Storage Hygiene.",
                            report.entries.len()
                        ),
                    });
                }
            }
        }

        // 9. Native subtitle provider quota & backoff alerts (via narrow sidecar hook)
        if let Some(ref lookup) = self.subtitle_health_lookup {
            for issue in lookup.subtitle_health_issues().await? {
                checks.push(HealthCheckItem {
                    source: "SubtitleProviderCheck".to_string(),
                    severity: if issue.is_error {
                        HealthSeverity::Error
                    } else {
                        HealthSeverity::Warning
                    },
                    message: redact_secrets_in_text(&issue.message),
                });
            }
        }

        Ok(checks)
    }

    /// Evaluate system health and emit a deduplicated `health_issue` outbox notification when
    /// new warnings or errors appear compared to the last observed degraded fingerprint.
    /// (Kept separate from `health()` so HTTP `GET /api/v1/system/health` remains strictly read-only.)
    pub async fn check_health_and_notify(&self) -> Result<Vec<HealthCheckItem>, CoreError> {
        let checks = self.health().await?;
        let degraded: Vec<&HealthCheckItem> = checks
            .iter()
            .filter(|c| c.severity != HealthSeverity::Ok)
            .collect();

        if degraded.is_empty() {
            let cleared = {
                let mut guard = self
                    .last_health_fingerprint
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                guard.take().is_some()
            };
            if cleared && let Some(ref events) = self.events {
                events.publish(DomainEvent::HealthUpdated);
            }
            return Ok(checks);
        }

        let mut parts: Vec<String> = degraded
            .iter()
            .map(|c| format!("{:?}:{}:{}", c.severity, c.source, c.message))
            .collect();
        parts.sort();
        let mut hasher = Sha256::new();
        for p in &parts {
            hasher.update(p.as_bytes());
            hasher.update(b"\n");
        }
        let fingerprint = hex::encode(hasher.finalize());

        let unchanged = {
            let guard = self
                .last_health_fingerprint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.as_deref() == Some(fingerprint.as_str())
        };

        if !unchanged {
            let issue_count = degraded.len();
            let summary_lines: Vec<String> = degraded
                .iter()
                .take(5)
                .map(|c| format!("[{}] {}", c.source, c.message))
                .collect();
            let message = if issue_count > 5 {
                format!(
                    "{} (+{} more)",
                    summary_lines.join("; "),
                    issue_count - 5
                )
            } else {
                summary_lines.join("; ")
            };
            let dedup_key = format!("health_issue:{}", &fingerprint[..16]);
            let notif_title = format!("Marquee Health Issue ({issue_count})");
            let payload = json!({
                "event": "health_issue",
                "title": notif_title,
                "message": message,
                "issue_count": issue_count,
                "issues": degraded,
            });
            self.db
                .write_tx(|tx| {
                    let dedup_key = dedup_key.clone();
                    let payload = payload.clone();
                    let notif_title = notif_title.clone();
                    let notif_body = message.clone();
                    Box::pin(async move {
                        OutboxDispatcher::enqueue_in_tx(
                            tx,
                            OutboxEventInput {
                                topic: OUTBOX_TOPIC_NOTIFICATION_DISPATCH.to_string(),
                                dedup_key: Some(dedup_key),
                                payload,
                            },
                        )
                        .await?;
                        let _ = crate::mobile_push::enqueue_mobile_notification_for_permission_tx(
                            tx,
                            "system.settings",
                            &crate::mobile_push::MobileNotificationInput {
                                category: "health_issue".to_string(),
                                title: notif_title,
                                body: notif_body,
                                deep_link: None,
                                metadata: crate::mobile_push::MobileNotificationMetadata {
                                    actions: vec!["open_health".to_string()],
                                    ..Default::default()
                                },
                            },
                        )
                        .await?;
                        Ok::<(), CoreError>(())
                    })
                })
                .await?;

            // Only advance the deduplication fingerprint after the outbox TX commits cleanly.
            {
                let mut guard = self
                    .last_health_fingerprint
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = Some(fingerprint);
            }
            if let Some(ref events) = self.events {
                events.publish(DomainEvent::HealthUpdated);
            }
        }

        Ok(checks)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use marquee_integrations::http::HttpClientFactory;
    use tempfile::TempDir;

    use super::*;
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKeySource;
    use crate::settings::SettingsService;

    #[tokio::test]
    async fn check_health_and_notify_emits_deduplicated_health_issue_notification() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("health_notify.sqlite");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(cfg.clone(), HttpClientFactory::new_default());
        let sys = SystemService::new(
            pools.clone(),
            cfg,
            settings,
            Utc::now(),
            SecretKeySource::Ephemeral,
            dir.path().to_path_buf(),
        );

        let checks = sys.check_health_and_notify().await.unwrap();
        assert!(!checks.is_empty());
        let count_after_first = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .count(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(count_after_first, 1);

        let _ = sys.check_health_and_notify().await.unwrap();
        let count_after_second = outbox_events::Entity::find()
            .filter(outbox_events::Column::Topic.eq(OUTBOX_TOPIC_NOTIFICATION_DISPATCH))
            .count(pools.read().conn())
            .await
            .unwrap();
        assert_eq!(count_after_second, 1);
    }
}
