//! Movie collection HTTP routes (`/collections/*`).
//!
//! Delegates collection CRUD, item membership, and TMDB collection sync triggers to
//! `marquee-core::catalog` and `marquee-core::jobs`.
//! Invariants: read endpoints require `library.view`; create, update, and sync endpoints require `library.manage`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::DEDUP_COLLECTION_SYNC;
use marquee_core::{
    CollectionDetail, CollectionPartView, CollectionSummary, EnqueueJobRequest,
    JOB_COLLECTION_SYNC, UpdateCollectionInput, UpsertCollectionInput, UpsertCollectionPartInput,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, LibraryId, MediaItemId, MinimumAvailability, QualityProfileId, QueueClass,
    RootFolderId,
};

use super::{deserialize_double_option, validate_image_url_opt, validate_overview_opt};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{RequireLibraryManage, RequireLibraryView, ServerState};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionPartResponse {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub has_file: bool,
    pub excluded: bool,
}

impl From<CollectionPartView> for CollectionPartResponse {
    fn from(v: CollectionPartView) -> Self {
        Self {
            tmdb_movie_id: v.tmdb_movie_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            release_date: v.release_date,
            media_item_id: v.media_item_id,
            has_file: v.has_file,
            excluded: v.excluded,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionSummaryResponse {
    pub id: CollectionId,
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backdrop_rev: Option<String>,
    pub monitored: bool,
    pub library_id: Option<LibraryId>,
    pub root_folder_id: Option<RootFolderId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub minimum_availability: MinimumAvailability,
    pub search_on_add: bool,
    pub part_count: usize,
    pub available_count: usize,
    pub owned_count: usize,
    pub missing_count: usize,
    pub parts: Vec<CollectionPartResponse>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<CollectionSummary> for CollectionSummaryResponse {
    fn from(v: CollectionSummary) -> Self {
        Self {
            id: v.id,
            tmdb_id: v.tmdb_id,
            title: v.title,
            overview: v.overview,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            poster_rev: v.poster_rev,
            backdrop_rev: v.backdrop_rev,
            monitored: v.monitored,
            library_id: v.library_id,
            root_folder_id: v.root_folder_id,
            quality_profile_id: v.quality_profile_id,
            minimum_availability: v.minimum_availability,
            search_on_add: v.search_on_add,
            part_count: v.part_count,
            available_count: v.available_count,
            owned_count: v.owned_count,
            missing_count: v.missing_count,
            parts: v.parts.into_iter().map(Into::into).collect(),
            last_synced_at: v.last_synced_at,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CollectionDetailResponse {
    pub summary: CollectionSummaryResponse,
    pub parts: Vec<CollectionPartResponse>,
}

impl From<CollectionDetail> for CollectionDetailResponse {
    fn from(v: CollectionDetail) -> Self {
        Self {
            summary: v.summary.into(),
            parts: v.parts.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertCollectionPartBody {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertCollectionBody {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    #[serde(default)]
    pub parts: Vec<UpsertCollectionPartBody>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateCollectionBody {
    pub monitored: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<LibraryId>)]
    pub library_id: Option<Option<LibraryId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RootFolderId>)]
    pub root_folder_id: Option<Option<RootFolderId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub search_on_add: Option<bool>,
}

#[utoipa::path(
    get,
    path = "/collections",
    tag = "Collections",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated movie collections", body = Paginated<CollectionSummaryResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_collections(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<CollectionSummaryResponse>>, ApiError> {
    let cols = state.runtime.catalog.list_collections(page).await?;
    Ok(Json(Paginated {
        items: cols.items.into_iter().map(Into::into).collect(),
        page: cols.page,
        page_size: cols.page_size,
        total: cols.total,
        has_more: cols.has_more,
        next_cursor: cols.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/collections",
    tag = "Collections",
    request_body = UpsertCollectionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Collection upserted", body = CollectionDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn upsert_collection(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<UpsertCollectionBody>,
) -> Result<(StatusCode, Json<CollectionDetailResponse>), ApiError> {
    state
        .check_interactive_rate_limit("collections.upsert", principal.user_id)
        .await?;
    if body.tmdb_id <= 0 {
        return Err(ApiError::validation(
            "tmdb_id",
            "tmdb_id must be a positive integer",
        ));
    }
    if body.parts.len() > 500 {
        return Err(ApiError::BadRequest(
            "collection parts cannot exceed 500 entries".to_string(),
        ));
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;
    for part in &body.parts {
        if part.tmdb_movie_id <= 0 {
            return Err(ApiError::validation(
                "parts.tmdb_movie_id",
                "part tmdb_movie_id must be a positive integer",
            ));
        }
        validate_image_url_opt("parts.poster_url", part.poster_url.as_deref())?;
    }
    let col = state
        .runtime
        .catalog
        .upsert_collection(UpsertCollectionInput {
            tmdb_id: body.tmdb_id,
            title: body.title,
            overview: body.overview,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            parts: body
                .parts
                .into_iter()
                .map(|p| UpsertCollectionPartInput {
                    tmdb_movie_id: p.tmdb_movie_id,
                    title: p.title,
                    year: p.year,
                    poster_url: p.poster_url,
                    release_date: p.release_date,
                })
                .collect(),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "collection.upserted",
            None,
            &ctx,
            json!({
                "collection_id": col.summary.id.as_i64(),
                "tmdb_id": col.summary.tmdb_id,
                "title": col.summary.title,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(col.into())))
}

#[utoipa::path(
    get,
    path = "/collections/{id}",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection detail", body = CollectionDetailResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_collection(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    let col = state
        .runtime
        .catalog
        .get_collection(CollectionId::new(id))
        .await?;
    Ok(Json(col.into()))
}

#[utoipa::path(
    patch,
    path = "/collections/{id}",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    request_body = UpdateCollectionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection updated", body = CollectionDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_collection(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateCollectionBody>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("collections.update", principal.user_id)
        .await?;
    let col = state
        .runtime
        .catalog
        .update_collection(
            CollectionId::new(id),
            UpdateCollectionInput {
                monitored: body.monitored,
                library_id: body.library_id,
                root_folder_id: body.root_folder_id,
                quality_profile_id: body.quality_profile_id,
                minimum_availability: body.minimum_availability,
                search_on_add: body.search_on_add,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "collection.updated",
            None,
            &ctx,
            json!({
                "collection_id": id,
                "monitored": col.summary.monitored,
            }),
        )
        .await;
    Ok(Json(col.into()))
}

#[utoipa::path(
    post,
    path = "/collections/sync",
    tag = "Collections",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Collection discovery and sync job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn sync_collections(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("collections.sync_all", principal.user_id)
        .await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_COLLECTION_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some(DEDUP_COLLECTION_SYNC.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "collection.sync_all_queued",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    post,
    path = "/collections/{id}/sync",
    tag = "Collections",
    params(("id" = CollectionId, Path, description = "Collection ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Collection refreshed from TMDB", body = CollectionDetailResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope),
        (status = 503, description = "Upstream TMDB service unavailable", body = ErrorEnvelope)
    )
)]
async fn sync_collection(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<Json<CollectionDetailResponse>, ApiError> {
    state
        .check_ops_rate_limit("collections.sync_one", principal.user_id)
        .await?;
    let col = state
        .runtime
        .catalog
        .sync_collection(CollectionId::new(id), &state.runtime.settings)
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "collection.synced",
            None,
            &ctx,
            json!({ "collection_id": id }),
        )
        .await;
    Ok(Json(col.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_collections, upsert_collection))
        .routes(routes!(sync_collections))
        .routes(routes!(get_collection, update_collection))
        .routes(routes!(sync_collection))
}
