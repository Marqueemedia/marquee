use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    extract::State,
    http::{HeaderName, HeaderValue, header},
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::{StreamExt as _, future, stream::Stream};
use serde_json::json;
use tokio_stream::wrappers::{BroadcastStream, errors::BroadcastStreamRecvError};

use marquee_core::events::DomainEvent;
use marquee_domain::UserId;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, MAX_SSE_CONNECTIONS_PER_USER, ServerState};
use crate::routes::jobs::is_library_job_kind;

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

fn event_allowed_for_principal(
    event: &DomainEvent,
    can_view_system: bool,
    can_view_queue: bool,
) -> bool {
    match event {
        DomainEvent::JobStarted { kind, .. }
        | DomainEvent::JobProgress { kind, .. }
        | DomainEvent::JobCompleted { kind, .. }
        | DomainEvent::JobFailed { kind, .. } => is_library_job_kind(kind) || can_view_system,
        DomainEvent::HealthUpdated => can_view_system,
        DomainEvent::QueueUpdated
        | DomainEvent::DownloadImported { .. }
        | DomainEvent::DownloadFailed { .. } => can_view_queue,
        DomainEvent::MediaUpdated { .. } => true,
    }
}

#[utoipa::path(
    get,
    path = "/events",
    tag = "Events",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Server-Sent Events stream for real-time domain updates"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Missing library.view permission", body = ErrorEnvelope),
        (status = 429, description = "Too many concurrent SSE streams", body = ErrorEnvelope)
    )
)]
pub async fn sse_events(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<impl IntoResponse, ApiError> {
    principal.require_permission("library.view")?;
    let can_view_system = principal.has_permission("system.settings");
    let can_view_queue = principal.has_permission("queue.view");

    let user_guard = {
        let mut guard = state
            .sse_user_counts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(principal.user_id).or_insert(0);
        if *entry >= MAX_SSE_CONNECTIONS_PER_USER {
            return Err(ApiError::TooManyRequests(
                "Too many active real-time event connections for user".to_string(),
            ));
        }
        *entry += 1;
        SseUserGuard {
            counts: state.sse_user_counts.clone(),
            user_id: principal.user_id,
        }
    };

    let permit = state.sse_semaphore.clone().try_acquire_owned().map_err(|_| {
        ApiError::TooManyRequests("Too many active real-time event connections".to_string())
    })?;

    let keep_guards = Arc::new((permit, user_guard));
    let rx = state.runtime.events.subscribe();
    let shutdown = state.runtime.shutdown.clone().cancelled_owned();

    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> =
        Box::pin(
            BroadcastStream::new(rx)
                .take_until(shutdown)
                .filter_map(move |msg| {
                    let _keep = Arc::clone(&keep_guards);
                    future::ready(match msg {
                        Ok(event)
                            if event_allowed_for_principal(
                                &event,
                                can_view_system,
                                can_view_queue,
                            ) =>
                        {
                            let name = event.event_name();
                            let payload =
                                serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_string());
                            Some(Ok(Event::default().event(name).data(payload)))
                        }
                        Ok(_) => None,
                        Err(BroadcastStreamRecvError::Lagged(missed)) => {
                            let payload = json!({ "missed": missed }).to_string();
                            Some(Ok(Event::default().event("system.resync").data(payload)))
                        }
                    })
                }),
        );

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
    Ok((headers, sse))
}
