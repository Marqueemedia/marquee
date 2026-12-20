use serde::Serialize;
use tokio::sync::broadcast;

use marquee_domain::{
    ImportListId, JobId, LibraryId, MediaItemId, MediaRequestId, RequestStatus, TrackedDownloadId,
    UserId,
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
    WatchlistUpdated {
        user_id: UserId,
    },
    ImportListSynced {
        import_list_id: ImportListId,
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
        let (tx, _) = broadcast::channel(512);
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
