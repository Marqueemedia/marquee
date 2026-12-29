//! HTTP routes for Media Issue Reporting, watcher coalescing, comments, and 1-click remediation.
//!
//! Owns `/api/v1/issues*` handlers and `utoipa` DTOs delegating exclusively to `RequestService`.
//! Invariants: household reporting/watching requires `library.view` (`RequireLibraryView`);
//! 1-click release replacement requires an interactive session holding `requests.manage`,
//! `library.delete`, and `queue.manage` (`SessionRequestsManageLibraryDeleteQueueManage`).

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::routes;

use marquee_core::{
    CreateMediaIssueInput, MediaIssueCategory, MediaIssueCommentView, MediaIssueCreateResult,
    MediaIssueListFilter, MediaIssueReplaceResult, MediaIssueStatus, MediaIssueSummaryView,
    MediaIssueView, ReplaceIssueReleaseInput, ResolveMediaIssueInput,
};
use marquee_domain::{EpisodeId, JobId, MediaFileId, MediaItemId, UserId, VersionTargetId};

use crate::error::ApiError;
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryView, RequireLibraryViewOrRequestsManage, RequireRequestsManage, ServerState,
    SessionRequestsManageLibraryDeleteQueueManage,
};
use crate::proxy::RequestContext;

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListIssuesQuery {
    pub status: Option<MediaIssueStatus>,
    pub active_only: Option<bool>,
    pub category: Option<MediaIssueCategory>,
    pub media_item_id: Option<MediaItemId>,
    pub limit: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaIssueCommentResponse {
    pub id: i64,
    pub author_user_id: Option<UserId>,
    pub author_username: Option<String>,
    pub is_system: bool,
    pub is_staff_only: bool,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

impl From<MediaIssueCommentView> for MediaIssueCommentResponse {
    fn from(v: MediaIssueCommentView) -> Self {
        Self {
            id: v.id,
            author_user_id: v.author_user_id,
            author_username: v.author_username,
            is_system: v.is_system,
            is_staff_only: v.is_staff_only,
            body: v.body,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaIssueResponse {
    pub id: i64,
    pub media_item_id: MediaItemId,
    pub media_title: String,
    pub media_type: String,
    pub media_year: Option<i32>,
    pub poster_url: Option<String>,
    pub version_target_id: Option<VersionTargetId>,
    pub target_label: Option<String>,
    pub season_number: Option<i32>,
    pub episode_id: Option<EpisodeId>,
    pub episode_number: Option<i32>,
    pub media_file_id: Option<MediaFileId>,
    pub reported_by_user_id: Option<UserId>,
    pub reported_by_username: Option<String>,
    pub category: MediaIssueCategory,
    pub status: MediaIssueStatus,
    pub remediation_kind: Option<String>,
    pub description: String,
    pub resolution_note: Option<String>,
    pub resolved_by_username: Option<String>,
    pub watcher_count: u64,
    pub is_watching: bool,
    pub is_reporter: bool,
    pub comments: Vec<MediaIssueCommentResponse>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
}

impl From<MediaIssueView> for MediaIssueResponse {
    fn from(v: MediaIssueView) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            media_title: v.media_title,
            media_type: v.media_type,
            media_year: v.media_year,
            poster_url: v.poster_url,
            version_target_id: v.version_target_id,
            target_label: v.target_label,
            season_number: v.season_number,
            episode_id: v.episode_id,
            episode_number: v.episode_number,
            media_file_id: v.media_file_id,
            reported_by_user_id: v.reported_by_user_id,
            reported_by_username: v.reported_by_username,
            category: v.category,
            status: v.status,
            remediation_kind: v.remediation_kind,
            description: v.description,
            resolution_note: v.resolution_note,
            resolved_by_username: v.resolved_by_username,
            watcher_count: v.watcher_count,
            is_watching: v.is_watching,
            is_reporter: v.is_reporter,
            comments: v.comments.into_iter().map(Into::into).collect(),
            created_at: v.created_at,
            updated_at: v.updated_at,
            resolved_at: v.resolved_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaIssueSummaryResponse {
    pub open: u64,
    pub remediating: u64,
    pub resolved: u64,
    pub dismissed: u64,
}

impl From<MediaIssueSummaryView> for MediaIssueSummaryResponse {
    fn from(v: MediaIssueSummaryView) -> Self {
        Self {
            open: v.open,
            remediating: v.remediating,
            resolved: v.resolved,
            dismissed: v.dismissed,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaIssueCreateResponse {
    pub issue: MediaIssueResponse,
    pub coalesced: bool,
}

impl From<MediaIssueCreateResult> for MediaIssueCreateResponse {
    fn from(v: MediaIssueCreateResult) -> Self {
        Self {
            issue: v.issue.into(),
            coalesced: v.coalesced,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaIssueReplaceResponse {
    pub issue: MediaIssueResponse,
    pub blocklisted_title: Option<String>,
    pub recycled_file: bool,
    pub search_job_id: Option<JobId>,
}

impl From<MediaIssueReplaceResult> for MediaIssueReplaceResponse {
    fn from(v: MediaIssueReplaceResult) -> Self {
        Self {
            issue: v.issue.into(),
            blocklisted_title: v.blocklisted_title,
            recycled_file: v.recycled_file,
            search_job_id: v.search_job_id,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMediaIssueBody {
    pub media_item_id: MediaItemId,
    pub version_target_id: Option<VersionTargetId>,
    pub season_number: Option<i32>,
    pub episode_id: Option<EpisodeId>,
    pub media_file_id: Option<MediaFileId>,
    pub category: MediaIssueCategory,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct WatchMediaIssueBody {
    pub watching: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddIssueCommentBody {
    pub body: String,
    #[serde(default)]
    pub is_staff_only: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReplaceIssueReleaseBody {
    pub version_target_id: Option<VersionTargetId>,
    #[serde(default)]
    pub recycle_immediately: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ResolveMediaIssueBody {
    pub status: MediaIssueStatus,
    pub resolution_note: Option<String>,
}

#[utoipa::path(
    get,
    path = "/issues",
    tag = "Issues",
    params(ListIssuesQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media issues visible to the caller", body = Vec<MediaIssueResponse>))
)]
async fn list_issues(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewOrRequestsManage(principal): RequireLibraryViewOrRequestsManage,
    Query(q): Query<ListIssuesQuery>,
) -> Result<Json<Vec<MediaIssueResponse>>, ApiError> {
    let items = state
        .runtime
        .requests
        .list_issues(
            &principal,
            MediaIssueListFilter {
                status: q.status,
                active_only: q.active_only.unwrap_or(false),
                category: q.category,
                media_item_id: q.media_item_id,
                limit: q.limit,
            },
        )
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/issues/summary",
    tag = "Issues",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Media issue counts by status", body = MediaIssueSummaryResponse))
)]
async fn get_issue_summary(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewOrRequestsManage(principal): RequireLibraryViewOrRequestsManage,
) -> Result<Json<MediaIssueSummaryResponse>, ApiError> {
    let summary = state.runtime.requests.get_issue_summary(&principal).await?;
    Ok(Json(summary.into()))
}

#[utoipa::path(
    get,
    path = "/issues/media/{media_item_id}",
    tag = "Issues",
    params(("media_item_id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Active media issues for this item", body = Vec<MediaIssueResponse>))
)]
async fn list_active_issues_for_media(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Path(media_item_id): Path<MediaItemId>,
) -> Result<Json<Vec<MediaIssueResponse>>, ApiError> {
    let items = state
        .runtime
        .requests
        .list_active_issues_for_media(&principal, media_item_id)
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/issues",
    tag = "Issues",
    request_body = CreateMediaIssueBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Issue created", body = MediaIssueCreateResponse),
        (status = 200, description = "Existing active issue coalesced as watcher", body = MediaIssueCreateResponse)
    )
)]
async fn report_issue(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    JsonObject(body): JsonObject<CreateMediaIssueBody>,
) -> Result<(StatusCode, Json<MediaIssueCreateResponse>), ApiError> {
    state
        .check_ops_rate_limit("issues.report", principal.user_id)
        .await?;
    let res = state
        .runtime
        .requests
        .report_issue(
            &principal,
            CreateMediaIssueInput {
                media_item_id: body.media_item_id,
                version_target_id: body.version_target_id,
                season_number: body.season_number,
                episode_id: body.episode_id,
                media_file_id: body.media_file_id,
                category: body.category,
                description: body.description,
            },
        )
        .await?;
    let code = if res.coalesced {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((code, Json(res.into())))
}

#[utoipa::path(
    post,
    path = "/issues/{id}/watch",
    tag = "Issues",
    params(("id" = i64, Path, description = "Issue ID")),
    request_body = WatchMediaIssueBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Updated issue watch state", body = MediaIssueResponse))
)]
async fn set_issue_watch(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<WatchMediaIssueBody>,
) -> Result<Json<MediaIssueResponse>, ApiError> {
    let view = state
        .runtime
        .requests
        .set_issue_watch(&principal, id, body.watching)
        .await?;
    Ok(Json(view.into()))
}

#[utoipa::path(
    post,
    path = "/issues/{id}/comments",
    tag = "Issues",
    params(("id" = i64, Path, description = "Issue ID")),
    request_body = AddIssueCommentBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 201, description = "Comment appended", body = MediaIssueCommentResponse))
)]
async fn add_issue_comment(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<AddIssueCommentBody>,
) -> Result<(StatusCode, Json<MediaIssueCommentResponse>), ApiError> {
    let comment = state
        .runtime
        .requests
        .add_issue_comment(&principal, id, &body.body, body.is_staff_only)
        .await?;
    Ok((StatusCode::CREATED, Json(comment.into())))
}

#[utoipa::path(
    post,
    path = "/issues/{id}/replace",
    tag = "Issues",
    params(("id" = i64, Path, description = "Issue ID")),
    request_body = ReplaceIssueReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses((status = 200, description = "1-click release replacement started", body = MediaIssueReplaceResponse))
)]
async fn replace_issue_release(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionRequestsManageLibraryDeleteQueueManage(principal): SessionRequestsManageLibraryDeleteQueueManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<ReplaceIssueReleaseBody>,
) -> Result<Json<MediaIssueReplaceResponse>, ApiError> {
    let res = state
        .runtime
        .requests
        .replace_issue_release(
            &principal,
            id,
            ReplaceIssueReleaseInput {
                version_target_id: body.version_target_id,
                recycle_immediately: body.recycle_immediately,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "issue.replace_release",
            Some(&id.to_string()),
            &ctx,
            json!({
                "media_item_id": res.issue.media_item_id,
                "version_target_id": res.issue.version_target_id,
                "recycle_immediately": body.recycle_immediately,
                "recycled_file": res.recycled_file,
                "blocklisted_title": res.blocklisted_title,
            }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/issues/{id}/resolve",
    tag = "Issues",
    params(("id" = i64, Path, description = "Issue ID")),
    request_body = ResolveMediaIssueBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Issue resolved or dismissed", body = MediaIssueResponse))
)]
async fn resolve_issue(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireRequestsManage(principal): RequireRequestsManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<ResolveMediaIssueBody>,
) -> Result<Json<MediaIssueResponse>, ApiError> {
    let view = state
        .runtime
        .requests
        .resolve_issue(
            &principal,
            id,
            ResolveMediaIssueInput {
                status: body.status,
                resolution_note: body.resolution_note,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "issue.resolved",
            Some(&id.to_string()),
            &ctx,
            json!({
                "status": view.status,
                "media_item_id": view.media_item_id,
            }),
        )
        .await;
    Ok(Json(view.into()))
}

pub(super) fn router_routes() -> utoipa_axum::router::OpenApiRouter<Arc<ServerState>> {
    utoipa_axum::router::OpenApiRouter::new()
        .routes(routes!(list_issues, report_issue))
        .routes(routes!(get_issue_summary))
        .routes(routes!(list_active_issues_for_media))
        .routes(routes!(set_issue_watch))
        .routes(routes!(add_issue_comment))
        .routes(routes!(replace_issue_release))
        .routes(routes!(resolve_issue))
}
