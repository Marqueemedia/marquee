//! Background job inspection, cancellation, and scheduled task HTTP routes (`/jobs/*`, `/schedules/*`).
//!
//! Exposes `AsyncJobAcceptedResponse` for `202 Accepted` handlers across the server and delegates
//! job listing, cancellation, and manual schedule runs to `marquee-core::jobs`.
//! Invariants: `GET /jobs*` allows `library.view` for library job kinds (or `system.settings` for
//! all jobs); `POST /jobs/{id}/cancel` requires `library.manage` (library) or `system.settings`
//! (system); schedule routes require `system.settings`. Mutations audit only effective transitions.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{EnqueueJobResult, JobScheduleView, JobView};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{JobId, JobState, QueueClass};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct AsyncJobAcceptedResponse {
    pub job_id: JobId,
    pub kind: String,
    pub state: JobState,
    pub deduplicated: bool,
}

impl From<EnqueueJobResult> for AsyncJobAcceptedResponse {
    fn from(r: EnqueueJobResult) -> Self {
        Self {
            job_id: r.job_id,
            kind: r.kind,
            state: r.state,
            deduplicated: r.deduplicated,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct JobResponse {
    pub id: JobId,
    pub kind: String,
    pub queue_class: QueueClass,
    pub dedup_key: Option<String>,
    pub priority: i32,
    pub payload: Value,
    pub state: JobState,
    pub progress_current: i32,
    pub progress_total: i32,
    pub progress_message: Option<String>,
    pub result: Option<Value>,
    pub error_message: Option<String>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

impl From<JobView> for JobResponse {
    fn from(v: JobView) -> Self {
        Self {
            id: v.id,
            kind: v.kind,
            queue_class: v.queue_class,
            dedup_key: v.dedup_key,
            priority: v.priority,
            payload: v.payload,
            state: v.state,
            progress_current: v.progress_current,
            progress_total: v.progress_total,
            progress_message: v.progress_message,
            result: v.result,
            error_message: v.error_message,
            attempts: v.attempts,
            max_attempts: v.max_attempts,
            created_at: v.created_at,
            started_at: v.started_at,
            finished_at: v.finished_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct JobScheduleResponse {
    pub task_key: String,
    pub enabled: bool,
    pub interval_secs: i32,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: DateTime<Utc>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub last_duration_ms: Option<i64>,
}

impl From<JobScheduleView> for JobScheduleResponse {
    fn from(s: JobScheduleView) -> Self {
        Self {
            task_key: s.task_key,
            enabled: s.enabled,
            interval_secs: s.interval_secs,
            last_run_at: s.last_run_at,
            next_run_at: s.next_run_at,
            last_status: s.last_status,
            last_message: s.last_message,
            last_duration_ms: s.last_duration_ms,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListJobsQuery {
    pub page: Option<u64>,
    pub page_size: Option<u64>,
    pub state: Option<JobState>,
    pub kind: Option<String>,
}

pub(crate) fn is_library_job_kind(kind: &str) -> bool {
    marquee_core::jobs::is_library_job_kind(kind)
}

pub(crate) fn is_queue_job_kind(kind: &str) -> bool {
    marquee_core::jobs::is_queue_job_kind(kind)
}

#[utoipa::path(
    get,
    path = "/jobs",
    tag = "Jobs",
    params(ListJobsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated background jobs", body = Paginated<JobResponse>),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_jobs(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<Paginated<JobResponse>>, ApiError> {
    let has_system = principal.has_permission("system.settings");
    let has_lib = principal.has_permission("library.view");
    let has_queue = principal.has_permission("queue.view");
    if !has_lib && !has_queue && !has_system {
        return Err(ApiError::Forbidden(
            "Requires library.view, queue.view, or system.settings permission".to_string(),
        ));
    }
    if !has_system {
        let requested_kind = query.kind.as_deref().map(str::trim).unwrap_or("");
        let allowed = !requested_kind.is_empty()
            && ((has_lib && is_library_job_kind(requested_kind))
                || (has_queue && is_queue_job_kind(requested_kind)));
        if !allowed {
            return Err(ApiError::Forbidden(
                "Viewing this job kind requires the matching view or system.settings permission"
                    .to_string(),
            ));
        }
    }
    let page = state
        .runtime
        .jobs
        .list(
            PageRequest {
                page: query.page,
                page_size: query.page_size,
            },
            query.state,
            query.kind.as_deref(),
        )
        .await?;

    Ok(Json(Paginated {
        items: page.items.into_iter().map(Into::into).collect(),
        page: page.page,
        page_size: page.page_size,
        total: page.total,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/jobs/{id}",
    tag = "Jobs",
    params(("id" = JobId, Path, description = "Job ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Job details", body = JobResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_job(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<JobResponse>, ApiError> {
    let has_system = principal.has_permission("system.settings");
    let has_lib = principal.has_permission("library.view");
    let has_queue = principal.has_permission("queue.view");
    if !has_lib && !has_queue && !has_system {
        return Err(ApiError::Forbidden(
            "Requires library.view, queue.view, or system.settings permission".to_string(),
        ));
    }
    let job = state.runtime.jobs.get(JobId::new(id)).await?;
    let visible = has_system
        || (has_lib && is_library_job_kind(&job.kind))
        || (has_queue && is_queue_job_kind(&job.kind));
    if !visible {
        return Err(ApiError::Forbidden(
            "Viewing this job requires the matching view or system.settings permission".to_string(),
        ));
    }
    Ok(Json(job.into()))
}

#[utoipa::path(
    post,
    path = "/jobs/{id}/cancel",
    tag = "Jobs",
    params(("id" = JobId, Path, description = "Job ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Cancellation requested", body = JobResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn cancel_job(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<JobResponse>, ApiError> {
    let has_system = principal.has_permission("system.settings");
    let has_lib_manage = principal.has_permission("library.manage");
    let has_queue_manage = principal.has_permission("queue.manage");
    if !has_lib_manage && !has_queue_manage && !has_system {
        return Err(ApiError::Forbidden(
            "Requires library.manage, queue.manage, or system.settings permission".to_string(),
        ));
    }
    let existing = state.runtime.jobs.get(JobId::new(id)).await?;
    if is_library_job_kind(&existing.kind) {
        if !has_lib_manage {
            return Err(ApiError::Forbidden(
                "Cancelling library jobs requires library.manage permission".to_string(),
            ));
        }
    } else if is_queue_job_kind(&existing.kind) {
        if !has_queue_manage {
            return Err(ApiError::Forbidden(
                "Cancelling queue jobs requires queue.manage permission".to_string(),
            ));
        }
    } else if !has_system {
        return Err(ApiError::Forbidden(
            "Cancelling non-library system jobs requires system.settings permission".to_string(),
        ));
    }
    let (job, cancelled_now) = state
        .runtime
        .jobs
        .cancel_with_outcome(JobId::new(id))
        .await?;
    if cancelled_now {
        state
            .record_audit(
                Some(principal.user_id),
                "jobs.cancelled",
                None,
                &ctx,
                json!({ "job_id": id, "kind": job.kind }),
            )
            .await;
    }
    Ok(Json(job.into()))
}

#[utoipa::path(
    get,
    path = "/schedules",
    tag = "Jobs",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List scheduled background tasks", body = [JobScheduleResponse])
    )
)]
async fn list_schedules(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<JobScheduleResponse>>, ApiError> {
    principal.require_permission("system.settings")?;
    let rows = state.runtime.jobs.list_schedules().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/schedules/{task_key}/run",
    tag = "Jobs",
    params(("task_key" = String, Path, description = "Schedule task key")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Scheduled task queued", body = AsyncJobAcceptedResponse),
        (status = 404, description = "Schedule not found", body = ErrorEnvelope)
    )
)]
async fn run_schedule_now(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(task_key): Path<String>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let clean_task_key = task_key.trim();
    if clean_task_key == marquee_core::JOB_CONFIG_BACKUP {
        // Scheduled `config_backup` creates full `.sqlite` DB snapshots and prunes retention
        // buckets, so it must enforce the same interactive Admin + `system.users` gate as
        // `POST /api/v1/system/backups` for SQLite backups.
        principal.require_admin_session()?;
        principal.require_permission("system.users")?;
    }
    let res = state
        .runtime
        .jobs
        .trigger_schedule_now(clean_task_key, Some(principal.user_id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "schedules.triggered",
            None,
            &ctx,
            json!({ "task_key": res.kind, "job_id": res.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(res.into())))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_jobs))
        .routes(routes!(get_job))
        .routes(routes!(cancel_job))
        .routes(routes!(list_schedules))
        .routes(routes!(run_schedule_now))
}
