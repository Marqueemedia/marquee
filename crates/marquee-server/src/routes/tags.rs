//! First-class entity tag HTTP routes (`/tags/*`).
//!
//! Delegates tag listing, creation, renaming, and deletion to `marquee-core::tags` and audits deletions.
//! Invariants: reads require `library.view`; create/update require `library.manage`; delete requires `library.delete`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::TagSummary;
use marquee_domain::TagId;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireLibraryManage};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct TagResponse {
    pub id: TagId,
    pub name: String,
    pub libraries: u64,
    pub indexers: u64,
    pub download_clients: u64,
    pub import_lists: u64,
    pub notification_channels: u64,
    pub media_servers: u64,
    pub total_usages: u64,
    pub created_at: DateTime<Utc>,
}

impl From<TagSummary> for TagResponse {
    fn from(s: TagSummary) -> Self {
        Self {
            id: s.id,
            name: s.name,
            libraries: s.libraries,
            indexers: s.indexers,
            download_clients: s.download_clients,
            import_lists: s.import_lists,
            notification_channels: s.notification_channels,
            media_servers: s.media_servers,
            total_usages: s.total_usages,
            created_at: s.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTagBody {
    pub name: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RenameTagBody {
    pub name: String,
}

#[utoipa::path(
    get,
    path = "/tags",
    tag = "Tags",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List all tags with usage counts", body = [TagResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn list_tags(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<TagResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let tags = state.runtime.tags.list().await?;
    Ok(Json(tags.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/tags",
    tag = "Tags",
    request_body = CreateTagBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Tag created", body = TagResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 409, description = "Duplicate tag name", body = ErrorEnvelope)
    )
)]
async fn create_tag(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<CreateTagBody>,
) -> Result<(StatusCode, Json<TagResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    let tag = state.runtime.tags.create(&body.name).await?;
    Ok((StatusCode::CREATED, Json(tag.into())))
}

#[utoipa::path(
    patch,
    path = "/tags/{id}",
    tag = "Tags",
    params(("id" = TagId, Path, description = "Tag ID")),
    request_body = RenameTagBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tag renamed", body = TagResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Target name already exists", body = ErrorEnvelope)
    )
)]
async fn rename_tag(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<RenameTagBody>,
) -> Result<Json<TagResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let tag = state
        .runtime
        .tags
        .rename_for_actor(
            TagId::new(id),
            &body.name,
            principal.has_permission("system.settings"),
        )
        .await?;
    Ok(Json(tag.into()))
}

#[utoipa::path(
    delete,
    path = "/tags/{id}",
    tag = "Tags",
    params(("id" = TagId, Path, description = "Tag ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Tag deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_tag(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.delete")?;
    let tag_id = TagId::new(id);
    state
        .runtime
        .tags
        .delete_for_actor(tag_id, principal.has_permission("system.settings"))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "tag.deleted",
            None,
            &ctx,
            json!({ "tag_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_tags, create_tag))
        .routes(routes!(rename_tag, delete_tag))
}
