//! In-process domain event definitions (`DomainEvent`) and broadcast `EventBus`.
//!
//! Owns all typed live event payloads and wire event names (`event_name`) emitted by Core and
//! sidecar services. Does *not* own SSE transport, per-user RBAC filtering (`marquee-server`),
//! or durable external side effects (`outbox`).
//! Invariants: events are published strictly after DB commit; wire names stay in test-verified
//! parity with `ui/src/api/events.ts`.

use serde::Serialize;
use tokio::sync::broadcast;

use marquee_domain::{
    EpisodeId, ImportListId, JobId, LibraryId, MediaItemId, MediaRequestId, RequestStatus,
    TrackedDownloadId, UserId, VersionTargetId,
};

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DomainEvent {
    JobStarted {
        job_id: JobId,
        kind: String,
        library_id: Option<LibraryId>,
    },
    JobProgress {
        job_id: JobId,
        kind: String,
        current: i32,
        total: i32,
        message: Option<String>,
    },
    JobCompleted {
        job_id: JobId,
        kind: String,
    },
    JobFailed {
        job_id: JobId,
        kind: String,
        error: String,
    },
    MediaUpdated {
        media_item_id: MediaItemId,
        reason: String,
    },
    QueueUpdated,
    DownloadImported {
        tracked_download_id: TrackedDownloadId,
        media_item_id: Option<MediaItemId>,
        title: String,
        is_upgrade: bool,
    },
    DownloadFailed {
        tracked_download_id: TrackedDownloadId,
        media_item_id: Option<MediaItemId>,
        title: String,
        reason: String,
    },
    HealthUpdated,
    RequestCreated {
        request_id: MediaRequestId,
        user_id: UserId,
    },
    RequestUpdated {
        request_id: MediaRequestId,
        user_id: UserId,
        status: RequestStatus,
    },
    /// Sanitized Time-to-Couch progress update (strictly omits indexer, tracker, client, and
    /// release-title fields so non-`queue.view` household users can subscribe safely).
    RequestProgressUpdated {
        version_target_id: VersionTargetId,
        episode_id: Option<EpisodeId>,
        stage: String,
        progress_pct: f64,
        eta_secs: Option<i64>,
    },
    IssueUpdated {
        issue_id: i64,
        media_item_id: MediaItemId,
    },
    WatchlistUpdated {
        user_id: UserId,
    },
    ImportListSynced {
        import_list_id: ImportListId,
        owner_user_id: Option<UserId>,
        item_count: i32,
    },
}

impl DomainEvent {
    pub const fn event_name(&self) -> &'static str {
        match self {
            Self::JobStarted { .. } => "job.started",
            Self::JobProgress { .. } => "job.progress",
            Self::JobCompleted { .. } => "job.completed",
            Self::JobFailed { .. } => "job.failed",
            Self::MediaUpdated { .. } => "media.updated",
            Self::QueueUpdated => "queue.updated",
            Self::DownloadImported { .. } => "download.imported",
            Self::DownloadFailed { .. } => "download.failed",
            Self::HealthUpdated => "health.updated",
            Self::RequestCreated { .. } => "request.created",
            Self::RequestUpdated { .. } => "request.updated",
            Self::RequestProgressUpdated { .. } => "request.progress",
            Self::IssueUpdated { .. } => "issue.updated",
            Self::WatchlistUpdated { .. } => "watchlist.updated",
            Self::ImportListSynced { .. } => "import_list.synced",
        }
    }
}

/// One-way domain event bus. Core services publish events here; transports (SSE)
/// and optional subscribers listen without introducing upward dependencies.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<DomainEvent>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(2048);
        Self { tx }
    }

    pub fn publish(&self, event: DomainEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DomainEvent> {
        self.tx.subscribe()
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    /// Canonical list of all `DomainEvent::event_name()` wire strings.
    fn all_domain_event_names() -> BTreeSet<&'static str> {
        let samples = [
            DomainEvent::JobStarted {
                job_id: JobId::new(1),
                kind: "k".into(),
                library_id: None,
            },
            DomainEvent::JobProgress {
                job_id: JobId::new(1),
                kind: "k".into(),
                current: 1,
                total: 2,
                message: None,
            },
            DomainEvent::JobCompleted {
                job_id: JobId::new(1),
                kind: "k".into(),
            },
            DomainEvent::JobFailed {
                job_id: JobId::new(1),
                kind: "k".into(),
                error: "e".into(),
            },
            DomainEvent::MediaUpdated {
                media_item_id: MediaItemId::new(1),
                reason: "r".into(),
            },
            DomainEvent::QueueUpdated,
            DomainEvent::DownloadImported {
                tracked_download_id: TrackedDownloadId::new(1),
                media_item_id: None,
                title: "t".into(),
                is_upgrade: false,
            },
            DomainEvent::DownloadFailed {
                tracked_download_id: TrackedDownloadId::new(1),
                media_item_id: None,
                title: "t".into(),
                reason: "r".into(),
            },
            DomainEvent::HealthUpdated,
            DomainEvent::RequestCreated {
                request_id: MediaRequestId::new(1),
                user_id: UserId::new_v7(),
            },
            DomainEvent::RequestUpdated {
                request_id: MediaRequestId::new(1),
                user_id: UserId::new_v7(),
                status: RequestStatus::Pending,
            },
            DomainEvent::WatchlistUpdated {
                user_id: UserId::new_v7(),
            },
            DomainEvent::ImportListSynced {
                import_list_id: ImportListId::new(1),
                owner_user_id: None,
                item_count: 1,
            },
        ];
        samples.iter().map(DomainEvent::event_name).collect()
    }

    /// Automated contract guard ensuring every `DomainEvent` emitted by Rust is subscribed
    /// to in `ui/src/api/events.ts` (`SseEventMap` + `SSE_EVENT_NAMES`).
    #[test]
    fn domain_events_stay_in_parity_with_frontend_sse_contract() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let ts_path = manifest_dir.join("../../ui/src/api/events.ts");
        let ts_src = std::fs::read_to_string(&ts_path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", ts_path.display()));

        for event_name in all_domain_event_names() {
            let map_needle = format!("'{event_name}':");
            assert!(
                ts_src.contains(&map_needle),
                "ui/src/api/events.ts SseEventMap is missing DomainEvent '{event_name}'"
            );
            let list_needle = format!("'{event_name}',");
            assert!(
                ts_src.contains(&list_needle),
                "ui/src/api/events.ts SSE_EVENT_NAMES is missing DomainEvent '{event_name}'"
            );
        }
    }
}
