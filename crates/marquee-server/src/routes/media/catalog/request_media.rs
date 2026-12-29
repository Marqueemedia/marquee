//! HTTP handler for `POST /api/v1/media/request` (admin quick-add + routing + target creation).
//!
//! Owns RBAC enforcement (`library.manage` + optional `queue.manage`), request body validation,
//! audit logging, and DTO mapping. Delegates catalog upsert, routing evaluation, target creation,
//! and optional search enqueueing to `AppRuntime::quick_add_media`.

use std::path::{Component, Path as FsPath};
use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde_json::json;

use marquee_core::QuickAddMediaInput;

use super::super::{
    MAX_TAG_IDS, validate_image_url_opt, validate_overview_opt, validate_positive_id_opt,
    validate_query_text_opt, validate_vec_bound,
};
use super::dto::{RequestMediaBody, RequestMediaResponse};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryManage, ServerState};
use crate::proxy::RequestContext;

#[utoipa::path(
    post,
    path = "/media/request",
    tag = "Media",
    request_body = RequestMediaBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Media item and version target created atomically", body = RequestMediaResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn request_media(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<RequestMediaBody>,
) -> Result<(StatusCode, Json<RequestMediaResponse>), ApiError> {
    if body.search_on_add {
        principal.require_permission("queue.manage")?;
    }
    state
        .check_interactive_rate_limit("media.request", principal.user_id)
        .await?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    validate_positive_id_opt("tmdb_id", body.tmdb_id)?;
    validate_positive_id_opt("tvdb_id", body.tvdb_id)?;
    validate_query_text_opt("imdb_id", body.imdb_id.as_deref(), 64)?;
    if let Some(ref folder_path) = body.folder_path
        && (folder_path.chars().any(char::is_control)
            || folder_path.chars().count() > 512
            || folder_path.split(['/', '\\']).any(|seg| seg == "..")
            || FsPath::new(folder_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir)))
    {
        return Err(ApiError::validation(
            "folder_path",
            "folder_path must be at most 512 characters and contain no control characters or '..' traversal segments",
        ));
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;

    let search_on_add = body.search_on_add;
    let result = state
        .runtime
        .quick_add_media(QuickAddMediaInput {
            media_type: body.media_type,
            title: body.title,
            year: body.year,
            tmdb_id: body.tmdb_id.map(i64::from),
            tvdb_id: body.tvdb_id.map(i64::from),
            imdb_id: body.imdb_id,
            overview: body.overview,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            library_id: body.library_id,
            root_folder_id: body.root_folder_id,
            folder_path: body.folder_path,
            label: body.label,
            quality_profile_id: body.quality_profile_id,
            monitored: body.monitored,
            monitor_preset: body.monitor_preset,
            monitor_new_items: body.monitor_new_items,
            series_type: body.series_type,
            episode_ordering: body.episode_ordering,
            minimum_availability: body.minimum_availability,
            use_season_folders: body.use_season_folders,
            tag_ids: body.tag_ids,
            search_on_add,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    state
        .record_audit(
            Some(principal.user_id),
            "media.requested",
            None,
            &ctx,
            json!({
                "media_item_id": result.media_item.id.as_i64(),
                "version_target_id": result.target.summary.id.as_i64(),
                "library_id": result.library_id.as_i64(),
                "search_on_add": search_on_add,
            }),
        )
        .await;

    Ok((
        StatusCode::CREATED,
        Json(RequestMediaResponse {
            media_item: result.media_item.into(),
            target: result.target.into(),
            search_job_id: result.search_job_id,
        }),
    ))
}
