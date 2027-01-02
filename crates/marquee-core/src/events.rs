//! In-process domain event definitions (`DomainEvent`), broadcast `EventBus`, and bounded
//! replay ring buffer for mobile SSE `Last-Event-ID` resume.
//!
//! Owns all typed live event payloads and wire event names (`event_name`) emitted by Core and
//! sidecar services, plus the instance-owned `(boot_id, seq, ring)` buffer.
//! Does *not* own SSE transport, per-user RBAC filtering (`marquee-server`), or durable external
//! side effects (`outbox`).
//! Invariants: events are published strictly after DB commit; wire names stay in test-verified
//! parity with `ui/src/api/events.ts`; zero `OnceLock` process globals.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::broadcast;
use uuid::Uuid;

use marquee_domain::{
    EpisodeId, ImportListId, JobId, LibraryId, MediaItemId, MediaRequestId, RequestStatus,
    TrackedDownloadId, UserId, VersionTargetId,
};

const EVENT_RING_CAPACITY: usize = 512;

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
    /// Summary-only activity monitor transition (emitted on stream start/stop/state/decision
    /// changes or monitor CRUD — never per-second progress ticks).
    ActivityUpdated {
        active_streams: u32,
        transcode_count: u32,
        total_bandwidth_kbps: u64,
        monitor_count: u64,
    },
    /// Summary-only Movie Night Matchmaker room update. `participant_user_ids` is used strictly
    /// server-side for SSE authorization filtering and omitted from JSON wire payloads.
    MatchmakerRoomUpdated {
        room_code: String,
        #[serde(skip_serializing)]
        participant_user_ids: Vec<UserId>,
        participant_count: u32,
        match_count: u32,
        closed: bool,
    },
    /// Emitted when every participant in a Movie Night Matchmaker swipe room votes `Yes`.
    MatchmakerMatched {
        room_code: String,
        #[serde(skip_serializing)]
        participant_user_ids: Vec<UserId>,
        media_type: String,
        tmdb_id: i32,
        title: String,
        media_item_id: Option<MediaItemId>,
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
            Self::ActivityUpdated { .. } => "activity.updated",
            Self::MatchmakerRoomUpdated { .. } => "matchmaker.room_updated",
            Self::MatchmakerMatched { .. } => "matchmaker.matched",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SequencedEvent {
    pub seq: u64,
    pub event: DomainEvent,
}

#[derive(Debug, Clone)]
pub enum EventReplayOutcome {
    None { head_seq: u64 },
    Replay { items: Vec<SequencedEvent>, head_seq: u64 },
    Reset { reason: &'static str, head_seq: u64 },
}

struct EventBusInner {
    boot_id: Uuid,
    seq: AtomicU64,
    ring: Mutex<VecDeque<SequencedEvent>>,
    tx: broadcast::Sender<DomainEvent>,
    seq_tx: broadcast::Sender<SequencedEvent>,
}

/// One-way domain event bus with a bounded instance-owned replay ring for SSE `Last-Event-ID`.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<EventBusInner>,
}

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(2048);
        let (seq_tx, _) = broadcast::channel(2048);
        Self {
            inner: Arc::new(EventBusInner {
                boot_id: Uuid::new_v4(),
                seq: AtomicU64::new(0),
                ring: Mutex::new(VecDeque::with_capacity(EVENT_RING_CAPACITY)),
                tx,
                seq_tx,
            }),
        }
    }

    pub fn boot_id(&self) -> Uuid {
        self.inner.boot_id
    }

    pub fn current_seq(&self) -> u64 {
        self.inner.seq.load(Ordering::Acquire)
    }

    pub fn publish(&self, event: DomainEvent) {
        let mut ring = self.inner.ring.lock().unwrap_or_else(|e| e.into_inner());
        let next_seq = self.inner.seq.fetch_add(1, Ordering::AcqRel) + 1;
        let item = SequencedEvent {
            seq: next_seq,
            event: event.clone(),
        };
        if ring.len() >= EVENT_RING_CAPACITY {
            ring.pop_front();
        }
        ring.push_back(item.clone());
        let _ = self.inner.tx.send(event);
        let _ = self.inner.seq_tx.send(item);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DomainEvent> {
        self.inner.tx.subscribe()
    }

    /// Subscribes to live sequenced events and optionally computes missed replay items from
    /// `last_event_id` (`<boot_id>:<seq>`). Subscribes to the broadcast channel before locking
    /// the ring buffer so zero events are missed across the handoff boundary.
    pub fn subscribe_with_replay(
        &self,
        last_event_id: Option<&str>,
    ) -> (Uuid, EventReplayOutcome, broadcast::Receiver<SequencedEvent>) {
        let rx = self.inner.seq_tx.subscribe();
        let ring = self.inner.ring.lock().unwrap_or_else(|e| e.into_inner());
        let head_seq = self.inner.seq.load(Ordering::Acquire);
        let Some(raw_cursor) = last_event_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return (
                self.inner.boot_id,
                EventReplayOutcome::None { head_seq },
                rx,
            );
        };
        let Some((boot_str, seq_str)) = raw_cursor.split_once(':') else {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "invalid_cursor",
                    head_seq,
                },
                rx,
            );
        };
        let Ok(cursor_boot) = Uuid::parse_str(boot_str) else {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "invalid_cursor",
                    head_seq,
                },
                rx,
            );
        };
        let Ok(cursor_seq) = seq_str.parse::<u64>() else {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "invalid_cursor",
                    head_seq,
                },
                rx,
            );
        };
        if cursor_boot != self.inner.boot_id {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "boot_mismatch",
                    head_seq,
                },
                rx,
            );
        }

        if cursor_seq > head_seq {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "future_cursor",
                    head_seq,
                },
                rx,
            );
        }
        let Some(oldest) = ring.front() else {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Replay {
                    items: Vec::new(),
                    head_seq,
                },
                rx,
            );
        };
        if cursor_seq + 1 < oldest.seq {
            return (
                self.inner.boot_id,
                EventReplayOutcome::Reset {
                    reason: "gap",
                    head_seq,
                },
                rx,
            );
        }
        let missed: Vec<SequencedEvent> = ring
            .iter()
            .filter(|item| item.seq > cursor_seq)
            .cloned()
            .collect();
        (
            self.inner.boot_id,
            EventReplayOutcome::Replay {
                items: missed,
                head_seq,
            },
            rx,
        )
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
                item_count: 0,
            },
            DomainEvent::RequestProgressUpdated {
                version_target_id: VersionTargetId::new(1),
                episode_id: None,
                stage: "downloading".into(),
                progress_pct: 50.0,
                eta_secs: Some(60),
            },
            DomainEvent::IssueUpdated {
                issue_id: 1,
                media_item_id: MediaItemId::new(1),
            },
        ];
        samples.iter().map(DomainEvent::event_name).collect()
    }

    #[test]
    fn event_bus_replay_and_reset_semantics() {
        let bus = EventBus::new();
        let boot = bus.boot_id();
        bus.publish(DomainEvent::QueueUpdated);
        bus.publish(DomainEvent::HealthUpdated);
        bus.publish(DomainEvent::QueueUpdated);

        let (_, replay, _) = bus.subscribe_with_replay(Some(&format!("{boot}:1")));
        match replay {
            EventReplayOutcome::Replay { items, head_seq } => {
                assert_eq!(head_seq, 3);
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].seq, 2);
                assert_eq!(items[1].seq, 3);
            }
            other => panic!("expected replay, got {other:?}"),
        }

        let (_, empty_replay, _) = bus.subscribe_with_replay(Some(&format!("{boot}:3")));
        match empty_replay {
            EventReplayOutcome::Replay { items, head_seq } => {
                assert_eq!(head_seq, 3);
                assert!(items.is_empty());
            }
            other => panic!("expected empty replay at head, got {other:?}"),
        }

        let (_, reset_boot, _) = bus.subscribe_with_replay(Some(&format!("{}:1", Uuid::new_v4())));
        assert!(matches!(
            reset_boot,
            EventReplayOutcome::Reset {
                reason: "boot_mismatch",
                head_seq: 3
            }
        ));

        for _ in 0..(EVENT_RING_CAPACITY + 10) {
            bus.publish(DomainEvent::QueueUpdated);
        }
        let (_, reset_gap, _) = bus.subscribe_with_replay(Some(&format!("{boot}:1")));
        assert!(matches!(
            reset_gap,
            EventReplayOutcome::Reset {
                reason: "gap",
                head_seq
            } if head_seq == 3 + (EVENT_RING_CAPACITY as u64) + 10
        ));
    }

    #[test]
    fn domain_event_names_match_ui_sse_event_map() {
        let ui_events_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../ui/src/api/events.ts");
        let ui_src = std::fs::read_to_string(&ui_events_path)
            .expect("read ui/src/api/events.ts");
        let expected = all_domain_event_names();
        for name in &expected {
            assert!(
                ui_src.contains(&format!("'{name}'")),
                "ui/src/api/events.ts missing DomainEvent wire name '{name}'"
            );
        }
    }
}
