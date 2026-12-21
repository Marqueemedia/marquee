//! HTTP handler for `POST /api/v1/media/request` (admin quick-add + routing + target creation).
//!
//! Owns RBAC enforcement (`library.manage` + optional `queue.manage`), request body validation,
//! audit logging, and DTO mapping. Delegates catalog upsert, routing evaluation, target creation,
//! and optional search enqueueing to `AppRuntime::quick_add_media`.

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde_json::json;

use marquee_core::QuickAddMediaInput;

use super::super::{validate_image_url_opt, validate_overview_opt};
use super::dto::{RequestMediaBody, RequestMediaResponse};
use crate::error::{ApiError, ErrorEnvelope};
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
        (status = 400, description = "Validation error", body = ErrorEnvelope)
    )
)]
pub(super) async fn request_media(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<RequestMediaBody>,
) -> Result<(StatusCode, Json<RequestMediaResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.search_on_add {
        principal.require_permission("queue.manage")?;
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
