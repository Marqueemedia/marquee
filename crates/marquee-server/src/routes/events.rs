//! Real-time Server-Sent Events (`/api/v1/events`) with RBAC filtering and live revocation.
//!
//! Owns per-connection permission filtering, connection caps, and live auth-invalidation teardown.
//! Does *not* publish domain events (`marquee-core::events`).
//! Invariants: terminates open streams immediately on `AuthInvalidation` matching the caller's
//! user, session, or API key (F-05/IAM-06); never emits request/watchlist/queue/system events
//! outside the caller's effective permissions.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    extract::{Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::{StreamExt as _, future, stream::{self, Stream}};
use serde::Deserialize;
use serde_json::json;
use tokio_stream::wrappers::{BroadcastStream, errors::BroadcastStreamRecvError};
use utoipa::IntoParams;

use marquee_core::events::{DomainEvent, EventReplayOutcome};
use marquee_core::AuthInvalidation;
use marquee_domain::UserId;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, MAX_SSE_CONNECTIONS_PER_USER, ServerState};
use crate::routes::jobs::{is_library_job_kind, is_queue_job_kind};

struct SseUserGuard {
    counts: Arc<Mutex<HashMap<UserId, usize>>>,
    user_id: UserId,
}

impl Drop for SseUserGuard {
    fn drop(&mut self) {
        let mut guard = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = guard.get_mut(&self.user_id) {
            if *count <= 1 {
                guard.remove(&self.user_id);
            } else {
                *count -= 1;
            }
        }
    }
}

const MAX_SSE_EVENT_FILTER_NAMES: usize = 32;

#[allow(clippy::too_many_arguments)]
fn event_allowed_for_principal(
    event: &DomainEvent,
    principal_user_id: UserId,
    is_interactive_session: bool,
    can_view_library: bool,
    can_view_system: bool,
    can_view_queue: bool,
    can_create_requests: bool,
    can_manage_requests: bool,
    can_manage_personal_lists: bool,
) -> bool {
    match event {
        DomainEvent::JobStarted { kind, .. }
        | DomainEvent::JobProgress { kind, .. }
        | DomainEvent::JobCompleted { kind, .. }
        | DomainEvent::JobFailed { kind, .. } => {
            (can_view_library && is_library_job_kind(kind))
                || (can_view_queue && is_queue_job_kind(kind))
                || can_view_system
        }
        DomainEvent::HealthUpdated => can_view_system,
        DomainEvent::QueueUpdated
        | DomainEvent::DownloadImported { .. }
        | DomainEvent::DownloadFailed { .. }
        | DomainEvent::ActivityUpdated { .. } => can_view_queue,
        DomainEvent::MediaUpdated { .. } => can_view_library,
        DomainEvent::ImportListSynced { owner_user_id, .. } => match owner_user_id {
            // Personal list sync events require an interactive session with `lists.personal` (M-15).
            Some(owner) => {
                *owner == principal_user_id && is_interactive_session && can_manage_personal_lists
            }
            None => can_view_system,
        },
        DomainEvent::RequestCreated { user_id, .. }
        | DomainEvent::RequestUpdated { user_id, .. } => {
            (*user_id == principal_user_id && can_create_requests) || can_manage_requests
        }
        DomainEvent::RequestProgressUpdated { .. } => {
            can_view_library || can_create_requests || can_manage_requests || can_view_queue
        }
        DomainEvent::IssueUpdated { .. } => can_view_library || can_manage_requests,
        DomainEvent::WatchlistUpdated { user_id } => {
            *user_id == principal_user_id
                && (can_view_library || can_create_requests || can_manage_requests)
        }
        DomainEvent::MatchmakerRoomUpdated {
            participant_user_ids,
            ..
        }
        | DomainEvent::MatchmakerMatched {
            participant_user_ids,
            ..
        } => {
            is_interactive_session
                && (can_view_library || can_create_requests)
                && participant_user_ids.contains(&principal_user_id)
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct SseEventsQuery {
    /// Optional comma-separated list of event names to subscribe to (e.g. `download.imported,media.updated`).
    pub events: Option<String>,
    /// Optional fallback for `Last-Event-ID` header (`<boot_id>:<seq>`) for clients that cannot set headers.
    pub last_event_id: Option<String>,
}

fn sse_too_many_requests(message: &str) -> Response {
    (
        [(header::RETRY_AFTER, HeaderValue::from_static("5"))],
        ApiError::TooManyRequests(message.to_string()).into_response(),
    )
        .into_response()
}

fn sanitize_event_for_principal(
    event: &DomainEvent,
    can_manage_library: bool,
    can_manage_queue: bool,
    can_view_system: bool,
) -> Option<DomainEvent> {
    if can_view_system {
        return None;
    }
    match event {
        DomainEvent::JobFailed {
            job_id, kind, ..
        } if is_library_job_kind(kind) && !can_manage_library => Some(DomainEvent::JobFailed {
            job_id: *job_id,
            kind: kind.clone(),
            error: "Job failed".to_string(),
        }),
        DomainEvent::JobFailed {
            job_id, kind, ..
        } if is_queue_job_kind(kind) && !can_manage_queue => Some(DomainEvent::JobFailed {
            job_id: *job_id,
            kind: kind.clone(),
            error: "Job failed".to_string(),
        }),
        _ => None,
    }
}

#[utoipa::path(
    get,
    path = "/events",
    tag = "Events",
    params(SseEventsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Server-Sent Events stream for real-time domain updates"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing permission to subscribe to real-time events", body = ErrorEnvelope),
        (status = 429, description = "Too many concurrent SSE streams", body = ErrorEnvelope)
    )
)]
pub async fn sse_events(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    headers: HeaderMap,
    Query(q): Query<SseEventsQuery>,
) -> Result<Response, ApiError> {
    let can_view_library = principal.has_permission("library.view");
    let can_manage_library = principal.has_permission("library.manage");
    let can_view_system = principal.has_permission("system.settings");
    let can_view_queue = principal.has_permission("queue.view");
    let can_manage_queue = principal.has_permission("queue.manage");
    let can_create_requests = principal.has_permission("requests.create");
    let can_manage_requests = principal.has_permission("requests.manage");
    let can_manage_personal_lists = principal.has_permission("lists.personal");
    let is_interactive_session = principal.auth_method.is_interactive_session();
    if !(can_view_library
        || can_view_system
        || can_view_queue
        || can_create_requests
        || can_manage_requests
        || (is_interactive_session && can_manage_personal_lists))
    {
        return Err(ApiError::Forbidden(
            "Missing permission to subscribe to real-time events".to_string(),
        ));
    }
    let principal_user_id = principal.user_id;
    let is_admin = principal.is_effective_admin();
    let principal_session_hash = principal.session_token_hash.clone();
    let principal_api_key_id = principal.api_key_id;
    let allowed_names: Arc<Option<HashSet<String>>> = Arc::new(q.events.and_then(|raw| {
        let set: HashSet<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(MAX_SSE_EVENT_FILTER_NAMES)
            .map(|s| s.to_ascii_lowercase())
            .collect();
        (!set.is_empty()).then_some(set)
    }));

    let user_guard = {
        let mut guard = state
            .sse_user_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(principal.user_id).or_insert(0);
        if *entry >= MAX_SSE_CONNECTIONS_PER_USER {
            return Ok(sse_too_many_requests(
                "Too many active real-time event connections for user",
            ));
        }
        *entry += 1;
        SseUserGuard {
            counts: state.sse_user_counts.clone(),
            user_id: principal.user_id,
        }
    };

    let permit = match state.sse_semaphore.clone().try_acquire_owned() {
        Ok(p) => p,
        Err(_) if is_admin || can_view_system => {
            match state.sse_admin_semaphore.clone().try_acquire_owned() {
                Ok(p) => p,
                Err(_) => {
                    return Ok(sse_too_many_requests(
                        "Too many active real-time event connections",
                    ));
                }
            }
        }
        Err(_) => {
            return Ok(sse_too_many_requests(
                "Too many active real-time event connections",
            ));
        }
    };

    let keep_guards = Arc::new((permit, user_guard));
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(q.last_event_id);
    let (boot_id, replay_outcome, rx) = state
        .runtime
        .events
        .subscribe_with_replay(last_event_id.as_deref());
    let mut inv_rx = state.runtime.auth.sessions().subscribe_invalidations();
    // Close the subscribe-after-auth TOCTOU window: if any revocation occurred between
    // `AuthUser` extraction and `subscribe_invalidations()`, re-verify live on `ReadDb`.
    if state.runtime.auth.sessions().epoch() != principal.auth_epoch
        && !state
            .runtime
            .auth
            .is_principal_still_valid(&principal)
            .await?
    {
        return Err(ApiError::Unauthorized(
            "Session or API key has been revoked or expired".to_string(),
        ));
    }

    // Enforce credential expiration on long-lived SSE streams, and bound Forward-Auth SSE
    // streams to 5 minutes so `EventSource` periodically re-validates live proxy headers.
    const FORWARD_AUTH_SSE_MAX_TTL: Duration = Duration::from_secs(300);
    let mut max_stream_ttl: Option<Duration> = principal.credential_expires_at.map(|exp| {
        let remaining = (exp - chrono::Utc::now()).num_milliseconds();
        if remaining <= 0 {
            Duration::ZERO
        } else {
            Duration::from_millis(remaining as u64)
        }
    });
    if principal.session_provider.as_deref() == Some("forward_auth") {
        max_stream_ttl = Some(match max_stream_ttl {
            Some(existing) => existing.min(FORWARD_AUTH_SSE_MAX_TTL),
            None => FORWARD_AUTH_SSE_MAX_TTL,
        });
    }
    if max_stream_ttl == Some(Duration::ZERO) {
        return Err(ApiError::Unauthorized(
            "Session or API key has expired".to_string(),
        ));
    }

    let shutdown = state.runtime.shutdown.clone();

    let stop_signal = async move {
        let expiry_sleep = async {
            match max_stream_ttl {
                Some(dur) => tokio::time::sleep(dur).await,
                None => future::pending::<()>().await,
            }
        };
        tokio::pin!(expiry_sleep);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = &mut expiry_sleep => break,
                recv = inv_rx.recv() => {
                    match recv {
                        Ok(AuthInvalidation::All) => break,
                        Ok(AuthInvalidation::User { user_id }) if user_id == principal_user_id => break,
                        Ok(AuthInvalidation::Session { token_hash })
                            if principal_session_hash.as_deref() == Some(token_hash.as_str()) => break,
                        Ok(AuthInvalidation::ApiKey { api_key_id, .. })
                            if principal_api_key_id == Some(api_key_id) => break,
                        Ok(_) => continue,
                        // Fail closed on broadcast lag or channel close so client re-authenticates.
                        Err(_) => break,
                    }
                }
            }
        }
    };

    let mut prefix_events: Vec<Result<Event, Infallible>> = Vec::new();
    let min_live_seq: u64 = match replay_outcome {
        EventReplayOutcome::None { head_seq } => head_seq,
        EventReplayOutcome::Replay { items, head_seq } => {
            let mut max_seq = head_seq;
            for item in items {
                max_seq = max_seq.max(item.seq);
                if !event_allowed_for_principal(
                    &item.event,
                    principal_user_id,
                    is_interactive_session,
                    can_view_library,
                    can_view_system,
                    can_view_queue,
                    can_create_requests,
                    can_manage_requests,
                    can_manage_personal_lists,
                ) {
                    continue;
                }
                let name = item.event.event_name();
                if let Some(ref set) = *allowed_names
                    && !set.contains(name)
                {
                    continue;
                }
                let sanitized = sanitize_event_for_principal(
                    &item.event,
                    can_manage_library,
                    can_manage_queue,
                    can_view_system,
                );
                let emitted = sanitized.as_ref().unwrap_or(&item.event);
                let payload =
                    serde_json::to_string(emitted).unwrap_or_else(|_| "{}".to_string());
                let id = format!("{boot_id}:{}", item.seq);
                prefix_events.push(Ok(Event::default().id(id).event(name).data(payload)));
            }
            max_seq
        }
        EventReplayOutcome::Reset { reason, head_seq } => {
            let payload = json!({ "resync": true, "reason": reason }).to_string();
            prefix_events.push(Ok(Event::default()
                .id(format!("{boot_id}:{head_seq}"))
                .event("system.resync")
                .data(payload)));
            head_seq
        }
    };

    let events_bus = state.runtime.events.clone();
    let live_guards = Arc::clone(&keep_guards);
    let live_stream = BroadcastStream::new(rx).filter_map(move |msg| {
        let _keep = Arc::clone(&live_guards);
        let filter = Arc::clone(&allowed_names);
        future::ready(match msg {
            Ok(item) if item.seq > min_live_seq => {
                if !event_allowed_for_principal(
                    &item.event,
                    principal_user_id,
                    is_interactive_session,
                    can_view_library,
                    can_view_system,
                    can_view_queue,
                    can_create_requests,
                    can_manage_requests,
                    can_manage_personal_lists,
                ) {
                    return future::ready(None);
                }
                let name = item.event.event_name();
                if let Some(ref set) = *filter
                    && !set.contains(name)
                {
                    return future::ready(None);
                }
                let id = format!("{boot_id}:{}", item.seq);
                let sanitized = sanitize_event_for_principal(
                    &item.event,
                    can_manage_library,
                    can_manage_queue,
                    can_view_system,
                );
                let emitted = sanitized.as_ref().unwrap_or(&item.event);
                let payload =
                    serde_json::to_string(emitted).unwrap_or_else(|_| "{}".to_string());
                Some(Ok(Event::default().id(id).event(name).data(payload)))
            }
            Ok(_) => None,
            Err(BroadcastStreamRecvError::Lagged(_missed)) => {
                let payload = json!({ "resync": true, "reason": "lagged" }).to_string();
                Some(Ok(Event::default()
                    .id(format!("{boot_id}:{}", events_bus.current_seq()))
                    .event("system.resync")
                    .data(payload)))
            }
        })
    });

    // Apply `take_until(stop_signal)` across the entire chained stream so revocations, expiry,
    // and shutdown interrupt draining `prefix_events` immediately.
    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(stream::iter(prefix_events).chain(live_stream).take_until(stop_signal));

    let sse = Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)));
    let headers = [
        (
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        ),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store"),
        ),
    ];
    Ok((headers, sse).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use marquee_domain::ImportListId;

    #[test]
    fn import_list_synced_sse_filter_isolates_personal_lists_from_admins() {
        let alice = UserId::new_v7();
        let admin = UserId::new_v7();
        let personal = DomainEvent::ImportListSynced {
            import_list_id: ImportListId::new(1),
            owner_user_id: Some(alice),
            item_count: 5,
        };
        let global = DomainEvent::ImportListSynced {
            import_list_id: ImportListId::new(2),
            owner_user_id: None,
            item_count: 10,
        };

        assert!(event_allowed_for_principal(
            &personal, alice, true, false, false, false, false, false, true
        ));
        assert!(!event_allowed_for_principal(
            &personal, alice, false, true, true, true, true, true, true
        ));
        assert!(!event_allowed_for_principal(
            &personal, alice, true, true, true, true, true, true, false
        ));
        assert!(!event_allowed_for_principal(
            &personal, admin, true, true, true, true, true, true, true
        ));
        assert!(event_allowed_for_principal(
            &global, admin, true, false, true, false, false, false, false
        ));
        assert!(!event_allowed_for_principal(
            &global, alice, true, true, false, false, true, false, true
        ));
    }

    #[test]
    fn matchmaker_sse_events_restrict_delivery_to_joined_interactive_participants() {
        let alice = UserId::new_v7();
        let bob = UserId::new_v7();
        let admin = UserId::new_v7();
        let matched = DomainEvent::MatchmakerMatched {
            room_code: "ABCD23".to_string(),
            participant_user_ids: vec![alice, bob],
            media_type: "movie".to_string(),
            tmdb_id: 550,
            title: "Fight Club".to_string(),
            media_item_id: None,
        };
        let updated = DomainEvent::MatchmakerRoomUpdated {
            room_code: "ABCD23".to_string(),
            participant_user_ids: vec![alice, bob],
            participant_count: 2,
            match_count: 1,
            closed: false,
        };

        assert!(event_allowed_for_principal(
            &matched, alice, true, true, false, false, false, false, false
        ));
        assert!(event_allowed_for_principal(
            &updated, bob, true, false, false, false, true, false, false
        ));
        // Non-interactive API key rejected even for a joined participant.
        assert!(!event_allowed_for_principal(
            &matched, alice, false, true, true, true, true, true, true
        ));
        // Non-participant Admin cannot snoop on private room events.
        assert!(!event_allowed_for_principal(
            &matched, admin, true, true, true, true, true, true, true
        ));
        assert!(!event_allowed_for_principal(
            &updated, admin, true, true, true, true, true, true, true
        ));
    }
}
