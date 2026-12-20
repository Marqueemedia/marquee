//! HTTP handler for `POST /api/v1/media/request` (admin quick-add + routing + target creation).
//!
//! Owns resolving target libraries/root folders (honoring `media_type` and `is_default`),
//! upserting the catalog item, creating its `version_target`, and optionally enqueueing a search job.
//! Does *not* own user media requests (`routes/requests`) or core catalog persistence (`marquee-core`).

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use serde_json::json;

use marquee_core::jobs::target_search_dedup_key;
use marquee_core::{
    CreateVersionTargetInput, EnqueueJobRequest, EvaluateRoutingInput, JOB_TARGET_SEARCH,
    UpsertMovieInput, UpsertSeriesInput,
};
use marquee_domain::{
    EpisodeOrdering, ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, QueueClass,
    RoutingMode, RoutingStage, SeriesType, SourceKind,
};

use super::super::{validate_image_url_opt, validate_overview_opt};
use super::dto::{RequestMediaBody, RequestMediaResponse};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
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
    AuthUser(principal): AuthUser,
    Json(body): Json<RequestMediaBody>,
) -> Result<(StatusCode, Json<RequestMediaResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if body.search_on_add {
        principal.require_permission("queue.manage")?;
    }
    validate_overview_opt("overview", body.overview.as_deref())?;
    validate_image_url_opt("poster_url", body.poster_url.as_deref())?;
    validate_image_url_opt("backdrop_url", body.backdrop_url.as_deref())?;

    let mut external_ids = Vec::new();
    if let Some(tid) = body.tmdb_id {
        let provider = match body.media_type {
            MediaType::Movie => ExternalIdProvider::TmdbMovie,
            MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
        };
        external_ids.push((provider, tid.to_string()));
    }
    if let Some(tvdb) = body.tvdb_id {
        external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
    }
    if let Some(ref imdb) = body.imdb_id
        && !imdb.trim().is_empty()
    {
        external_ids.push((ExternalIdProvider::Imdb, imdb.trim().to_string()));
    }

    let media_item = match body.media_type {
        MediaType::Movie => {
            state
                .runtime
                .catalog
                .upsert_movie(UpsertMovieInput {
                    title: body.title.clone(),
                    year: body.year,
                    overview: body.overview.clone(),
                    status: None,
                    poster_url: body.poster_url.clone(),
                    backdrop_url: body.backdrop_url.clone(),
                    runtime_mins: None,
                    content_rating: None,
                    original_language: None,
                    in_cinemas_date: None,
                    digital_release_date: None,
                    physical_release_date: None,
                    collection_id: None,
                    external_ids,
                    aliases: Vec::new(),
                    genres: Vec::new(),
                    synced_now: false,
                })
                .await?
        }
        MediaType::Series | MediaType::Anime => {
            state
                .runtime
                .catalog
                .upsert_series(UpsertSeriesInput {
                    media_type: body.media_type,
                    title: body.title.clone(),
                    year: body.year,
                    overview: body.overview.clone(),
                    status: None,
                    poster_url: body.poster_url.clone(),
                    backdrop_url: body.backdrop_url.clone(),
                    runtime_mins: None,
                    content_rating: None,
                    original_language: None,
                    series_type: if body.media_type == MediaType::Anime {
                        SeriesType::Anime
                    } else {
                        SeriesType::Standard
                    },
                    broadcast_type: None,
                    network_name: None,
                    episode_ordering: EpisodeOrdering::TmdbAired,
                    tmdb_episode_group_id: None,
                    external_ids,
                    aliases: Vec::new(),
                    genres: Vec::new(),
                    synced_now: false,
                })
                .await?
        }
    };

    // Resolve target library: explicit -> routing rules -> default enabled library for media_type -> first enabled/matching library.
    let libs = state.runtime.libraries.list().await?;
    let mut routed_root_folder_id = None;
    let mut routed_label = None;
    let mut routed_by_rule_id = None;
    let chosen_lib_id = if let Some(explicit) = body.library_id {
        explicit
    } else {
        let routed_output = state
            .runtime
            .routing
            .evaluate_for_context(EvaluateRoutingInput {
                stage: RoutingStage::Add,
                media_type: body.media_type,
                media_item_id: Some(media_item.id),
                moving_target_id: None,
                tag_ids: body.tag_ids.clone(),
                genre_ids: media_item.genres.iter().map(|g| g.id).collect(),
                quality_profile_id: body.quality_profile_id,
                has_file: false,
                file_resolution: None,
                file_hdr_format: None,
                content_rating: media_item.content_rating.clone(),
                original_language: media_item.original_language.clone(),
                edition: None,
                proposed_folder_path: body.folder_path.clone(),
                proposed_label: body.label.clone(),
            })
            .await
            .ok();
        let routed = if let Some(out) = routed_output
            && let Some(lib_id) = out.evaluation.target_library_id
        {
            routed_root_folder_id = out.evaluation.target_root_folder_id;
            routed_label = out.resolved_label;
            routed_by_rule_id = out.evaluation.matched_rule_id;
            Some(lib_id)
        } else {
            None
        };
        routed
            .or_else(|| {
                libs.iter()
                    .find(|l| l.media_type == body.media_type && l.enabled && l.is_default)
                    .map(|l| l.id)
            })
            .or_else(|| {
                libs.iter()
                    .find(|l| l.media_type == body.media_type && l.enabled)
                    .map(|l| l.id)
            })
            .or_else(|| {
                libs.iter()
                    .find(|l| l.media_type == body.media_type)
                    .map(|l| l.id)
            })
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "No '{}' library is configured; create a library or pass library_id",
                    body.media_type.as_str()
                ))
            })?
    };

    let lib = state.runtime.libraries.get(chosen_lib_id).await?;
    let root_folder_id = body
        .root_folder_id
        .or_else(|| {
            routed_root_folder_id.filter(|rf_id| lib.root_folders.iter().any(|rf| rf.id == *rf_id))
        })
        .or_else(|| {
            lib.root_folders
                .iter()
                .find(|rf| rf.is_default)
                .or_else(|| lib.root_folders.first())
                .map(|rf| rf.id)
        })
        .ok_or_else(|| {
            ApiError::BadRequest(format!(
                "Library '{}' has no root folders configured",
                lib.name
            ))
        })?;

    let folder_path = body
        .folder_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let safe_title: String = media_item
                .title
                .chars()
                .filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
                .collect();
            match media_item.year {
                Some(y) => format!("{} ({y})", safe_title.trim()),
                None => safe_title.trim().to_string(),
            }
        });

    let target = state
        .runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: media_item.id,
                library_id: chosen_lib_id,
                root_folder_id,
                label: body
                    .label
                    .or(routed_label)
                    .unwrap_or_else(|| "Default".to_string()),
                folder_path,
                quality_profile_id: body.quality_profile_id.or(lib.default_quality_profile_id),
                monitored: body.monitored,
                monitor_preset: body.monitor_preset.unwrap_or(MonitorPreset::All),
                edition: None,
                preferred_language: None,
                minimum_availability: body
                    .minimum_availability
                    .unwrap_or(MinimumAvailability::Released),
                use_season_folders: body.use_season_folders,
                source_kind: SourceKind::Manual,
                tag_ids: body.tag_ids,
                inherit_library_defaults: true,
            },
            RoutingMode::Auto,
            routed_by_rule_id,
        )
        .await?;

    let mut search_job_id = None;
    if body.search_on_add {
        let tid = target.summary.id;
        if let Ok(enqueued) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(tid.as_i64())),
                priority: 10,
                payload: json!({ "version_target_id": tid.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            search_job_id = Some(enqueued.job_id);
        }
    }

    state
        .record_audit(
            Some(principal.user_id),
            "media.requested",
            None,
            &ctx,
            json!({
                "media_item_id": media_item.id.as_i64(),
                "version_target_id": target.summary.id.as_i64(),
                "library_id": chosen_lib_id.as_i64(),
                "search_on_add": body.search_on_add,
            }),
        )
        .await;

    Ok((
        StatusCode::CREATED,
        Json(RequestMediaResponse {
            media_item: media_item.into(),
            target: target.into(),
            search_job_id,
        }),
    ))
}
