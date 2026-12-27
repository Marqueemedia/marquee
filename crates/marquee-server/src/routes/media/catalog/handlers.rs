//! HTTP handlers for `/api/v1/media` listing, detail, upsert, refresh, rescan, episode sync, and deletion.
//!
//! Owns Axum extraction, input validation (`validate_upsert_media_common`), RBAC checks, rate
//! limiting, audit logging, and delegation to `CatalogService`, `TargetService`, and `JobEngine`.
//! Does *not* own the combined add-and-route flow (`request_media`) or rematch (`unmatched`).
//! Invariants: typed RBAC extractors run before `Path`/`Query`/`JsonObject`.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde_json::json;

use marquee_core::{
    EnqueueJobRequest, EpisodeListFilter, JOB_LIBRARY_RESCAN, MediaCatalogFilter,
    UpdateMediaItemInput, UpsertAliasInput, UpsertEpisodeInput, UpsertMovieInput,
    UpsertSeasonInput, UpsertSeriesInput,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    CollectionId, EpisodeId, LibraryId, MediaItemId, QueueClass, TagId, VersionTargetId,
};

use super::super::targets::DeleteTargetQuery;
use super::super::{
    MAX_QUERY_TEXT_CHARS, validate_image_url_opt, validate_overview_opt, validate_query_text_opt,
};
use super::dto::{
    EpisodeDetailResponse, EpisodeSyncResponse, GenreResponse, GetEpisodeQuery, ListEpisodesQuery,
    ListMediaQuery, MediaItemDetailResponse, MediaItemSummaryResponse, SyncEpisodesBody,
    UpdateMediaItemBody, UpsertMovieBody, UpsertSeriesBody,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryDelete, RequireLibraryManage, RequireLibraryView, ServerState,
};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn validate_upsert_media_common(
    aliases_len: usize,
    genres_len: usize,
    external_ids_len: usize,
    overview: Option<&str>,
    poster_url: Option<&str>,
    backdrop_url: Option<&str>,
    runtime_mins: Option<i32>,
) -> Result<(), ApiError> {
    if aliases_len > 100 || genres_len > 50 || external_ids_len > 50 {
        return Err(ApiError::BadRequest(
            "aliases (max 100), genres (max 50), or external_ids (max 50) limit exceeded"
                .to_string(),
        ));
    }
    validate_overview_opt("overview", overview)?;
    validate_image_url_opt("poster_url", poster_url)?;
    validate_image_url_opt("backdrop_url", backdrop_url)?;
    if runtime_mins.is_some_and(|r| r < 0) {
        return Err(ApiError::validation(
            "runtime_mins",
            "runtime_mins must be non-negative",
        ));
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/media",
    tag = "Media",
    params(ListMediaQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated catalog media items", body = Paginated<MediaItemSummaryResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_media(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<ListMediaQuery>,
) -> Result<Json<Paginated<MediaItemSummaryResponse>>, ApiError> {
    validate_query_text_opt("search", q.search.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    validate_query_text_opt(
        "content_rating",
        q.content_rating.as_deref(),
        MAX_QUERY_TEXT_CHARS,
    )?;
    validate_query_text_opt("genre", q.genre.as_deref(), MAX_QUERY_TEXT_CHARS)?;
    validate_query_text_opt("imdb_id", q.imdb_id.as_deref(), 32)?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .catalog
        .list_items(
            MediaCatalogFilter {
                media_type: q.media_type,
                search: q.search,
                year: q.year,
                content_rating: q.content_rating,
                genre: q.genre,
                collection_id: q.collection_id.map(CollectionId::new),
                tmdb_id: q.tmdb_id,
                tvdb_id: q.tvdb_id,
                imdb_id: q.imdb_id,
                library_id: q.library_id.map(LibraryId::new),
                tag_id: q.tag_id.map(TagId::new),
                monitored: q.monitored,
                has_file: q.has_file,
                sort_by: q.sort_by,
                sort_dir: q.sort_dir,
            },
            page,
        )
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/media/movies",
    tag = "Media",
    request_body = UpsertMovieBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Movie upserted", body = MediaItemDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn upsert_movie(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<UpsertMovieBody>,
) -> Result<(StatusCode, Json<MediaItemDetailResponse>), ApiError> {
    state
        .check_interactive_rate_limit("media.upsert", principal.user_id)
        .await?;
    validate_upsert_media_common(
        body.aliases.len(),
        body.genres.len(),
        body.external_ids.len(),
        body.overview.as_deref(),
        body.poster_url.as_deref(),
        body.backdrop_url.as_deref(),
        body.runtime_mins,
    )?;
    let item = state
        .runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: body.title,
            year: body.year,
            overview: body.overview,
            status: body.status,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            runtime_mins: body.runtime_mins,
            content_rating: body.content_rating,
            original_language: body.original_language,
            collection_id: body.collection_id,
            in_cinemas_date: body.in_cinemas_date,
            digital_release_date: body.digital_release_date,
            physical_release_date: body.physical_release_date,
            external_ids: body
                .external_ids
                .into_iter()
                .map(|e| (e.provider, e.external_id))
                .collect(),
            aliases: body
                .aliases
                .into_iter()
                .map(|a| UpsertAliasInput {
                    alias: a.alias,
                    language: a.language,
                    source: a.source,
                })
                .collect(),
            genres: body.genres,
            synced_now: body.synced_now,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.movie_upserted",
            None,
            &ctx,
            json!({ "media_item_id": item.id.as_i64(), "title": item.title }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    post,
    path = "/media/series",
    tag = "Media",
    request_body = UpsertSeriesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Series/Anime upserted", body = MediaItemDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn upsert_series(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<UpsertSeriesBody>,
) -> Result<(StatusCode, Json<MediaItemDetailResponse>), ApiError> {
    state
        .check_interactive_rate_limit("media.upsert", principal.user_id)
        .await?;
    validate_upsert_media_common(
        body.aliases.len(),
        body.genres.len(),
        body.external_ids.len(),
        body.overview.as_deref(),
        body.poster_url.as_deref(),
        body.backdrop_url.as_deref(),
        body.runtime_mins,
    )?;
    let episode_ordering = match body.episode_ordering {
        Some(eo) => eo,
        None => state.runtime.settings.default_episode_ordering().await,
    };
    let item = state
        .runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type: body.media_type,
            title: body.title,
            year: body.year,
            overview: body.overview,
            status: body.status,
            poster_url: body.poster_url,
            backdrop_url: body.backdrop_url,
            runtime_mins: body.runtime_mins,
            content_rating: body.content_rating,
            original_language: body.original_language,
            series_type: body.series_type,
            broadcast_type: body.broadcast_type,
            network_name: body.network_name,
            episode_ordering,
            tmdb_episode_group_id: body.tmdb_episode_group_id,
            external_ids: body
                .external_ids
                .into_iter()
                .map(|e| (e.provider, e.external_id))
                .collect(),
            aliases: body
                .aliases
                .into_iter()
                .map(|a| UpsertAliasInput {
                    alias: a.alias,
                    language: a.language,
                    source: a.source,
                })
                .collect(),
            genres: body.genres,
            synced_now: body.synced_now,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.series_upserted",
            None,
            &ctx,
            json!({ "media_item_id": item.id.as_i64(), "title": item.title }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(item.into())))
}

#[utoipa::path(
    get,
    path = "/media/genres",
    tag = "Media",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List catalog genres", body = [GenreResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_genres(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<GenreResponse>>, ApiError> {
    let genres = state.runtime.catalog.list_genres().await?;
    Ok(Json(genres.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/media/{id}",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media item details", body = MediaItemDetailResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_media_item(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    let item = state
        .runtime
        .catalog
        .get_item(MediaItemId::new(id))
        .await?;
    Ok(Json(item.into()))
}

#[utoipa::path(
    patch,
    path = "/media/{id}",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = UpdateMediaItemBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media item updated", body = MediaItemDetailResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_media_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateMediaItemBody>,
) -> Result<Json<MediaItemDetailResponse>, ApiError> {
    state
        .check_interactive_rate_limit("media.update", principal.user_id)
        .await?;
    if let Some(ref aliases) = body.aliases
        && aliases.len() > 100
    {
        return Err(ApiError::BadRequest(
            "aliases cannot exceed 100 entries".to_string(),
        ));
    }
    if let Some(ref genres) = body.genres
        && genres.len() > 50
    {
        return Err(ApiError::BadRequest(
            "genres cannot exceed 50 entries".to_string(),
        ));
    }
    if let Some(ref ov) = body.overview {
        validate_overview_opt("overview", ov.as_deref())?;
    }
    if let Some(ref p) = body.poster_url {
        validate_image_url_opt("poster_url", p.as_deref())?;
    }
    if let Some(ref b) = body.backdrop_url {
        validate_image_url_opt("backdrop_url", b.as_deref())?;
    }
    if matches!(body.runtime_mins, Some(Some(r)) if r < 0) {
        return Err(ApiError::validation(
            "runtime_mins",
            "runtime_mins must be non-negative",
        ));
    }
    let updated = state
        .runtime
        .catalog
        .update_media_item(
            MediaItemId::new(id),
            UpdateMediaItemInput {
                media_type: body.media_type,
                title: body.title,
                year: body.year,
                overview: body.overview,
                status: body.status,
                poster_url: body.poster_url,
                backdrop_url: body.backdrop_url,
                runtime_mins: body.runtime_mins,
                content_rating: body.content_rating,
                original_language: body.original_language,
                in_cinemas_date: body.in_cinemas_date,
                digital_release_date: body.digital_release_date,
                physical_release_date: body.physical_release_date,
                series_type: body.series_type,
                episode_ordering: body.episode_ordering,
                tmdb_episode_group_id: body.tmdb_episode_group_id,
                network_name: body.network_name,
                broadcast_type: body.broadcast_type,
                aliases: body.aliases.map(|list| {
                    list.into_iter()
                        .map(|a| UpsertAliasInput {
                            alias: a.alias,
                            language: a.language,
                            source: a.source,
                        })
                        .collect()
                }),
                genres: body.genres,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.item_updated",
            None,
            &ctx,
            json!({ "media_item_id": id }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/media/{id}",
    tag = "Media",
    params(
        ("id" = MediaItemId, Path, description = "Media item ID"),
        DeleteTargetQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Media item and all its version targets deleted"),
        (status = 400, description = "Invalid ID or query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_media_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryDelete(principal): RequireLibraryDelete,
    Path(id): Path<i64>,
    Query(q): Query<DeleteTargetQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("media.delete", principal.user_id)
        .await?;
    state
        .runtime
        .targets
        .delete_media_item(
            MediaItemId::new(id),
            q.delete_files,
            q.add_import_exclusion,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.item_deleted",
            None,
            &ctx,
            json!({
                "media_item_id": id,
                "delete_files": q.delete_files,
                "add_import_exclusion": q.add_import_exclusion,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/media/{id}/episodes/sync",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = SyncEpisodesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Seasons and episodes synchronized", body = EpisodeSyncResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn sync_media_episodes(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SyncEpisodesBody>,
) -> Result<Json<EpisodeSyncResponse>, ApiError> {
    state
        .check_ops_rate_limit("media.episodes_sync", principal.user_id)
        .await?;
    if body.seasons.len() > 200 {
        return Err(ApiError::BadRequest(
            "seasons cannot exceed 200 entries".to_string(),
        ));
    }
    let total_episodes: usize = body.seasons.iter().map(|s| s.episodes.len()).sum();
    if total_episodes > 5000 {
        return Err(ApiError::BadRequest(
            "total episodes cannot exceed 5000 entries".to_string(),
        ));
    }
    for s in &body.seasons {
        if s.season_number < 0 {
            return Err(ApiError::validation(
                "season_number",
                "season_number must be non-negative",
            ));
        }
        validate_overview_opt("overview", s.overview.as_deref())?;
        validate_image_url_opt("poster_url", s.poster_url.as_deref())?;
        for e in &s.episodes {
            if e.episode_number < 0 {
                return Err(ApiError::validation(
                    "episode_number",
                    "episode_number must be non-negative",
                ));
            }
            if e.runtime_mins.is_some_and(|r| r < 0) {
                return Err(ApiError::validation(
                    "runtime_mins",
                    "runtime_mins must be non-negative",
                ));
            }
            validate_overview_opt("overview", e.overview.as_deref())?;
        }
    }
    let seasons = body
        .seasons
        .into_iter()
        .map(|s| UpsertSeasonInput {
            season_number: s.season_number,
            name: s.name,
            overview: s.overview,
            poster_url: s.poster_url,
            air_date: s.air_date,
            episodes: s
                .episodes
                .into_iter()
                .map(|e| UpsertEpisodeInput {
                    episode_number: e.episode_number,
                    tvdb_id: e.tvdb_id,
                    absolute_number: e.absolute_number,
                    scene_season_number: e.scene_season_number,
                    scene_episode_number: e.scene_episode_number,
                    scene_absolute_number: e.scene_absolute_number,
                    title: e.title,
                    overview: e.overview,
                    air_date: e.air_date,
                    air_timestamp: e.air_timestamp,
                    runtime_mins: e.runtime_mins,
                })
                .collect(),
        })
        .collect();
    let res = state
        .runtime
        .catalog
        .sync_seasons_and_episodes(MediaItemId::new(id), seasons, Some(&state.runtime.quality))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.episodes_synced",
            None,
            &ctx,
            json!({
                "media_item_id": id,
                "seasons_upserted": res.seasons_upserted,
                "episodes_upserted": res.episodes_upserted,
            }),
        )
        .await;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media/{id}/rescan",
    tag = "Media",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Rescan job queued", body = AsyncJobAcceptedResponse),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn rescan_media_item(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_interactive_rate_limit("media.rescan", principal.user_id)
        .await?;
    let mid = MediaItemId::new(id);
    let _ = state.runtime.catalog.get_item(mid).await?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_LIBRARY_RESCAN.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(format!("rescan:media:{id}")),
            priority: 5,
            payload: json!({ "media_item_id": mid }),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.rescan_queued",
            None,
            &ctx,
            json!({ "media_item_id": id, "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/episodes",
    tag = "Media",
    params(ListEpisodesQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated episodes", body = Paginated<EpisodeDetailResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_episodes(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Query(q): Query<ListEpisodesQuery>,
) -> Result<Json<Paginated<EpisodeDetailResponse>>, ApiError> {
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .catalog
        .list_episodes(
            EpisodeListFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                season_number: q.season_number,
                monitored: q.monitored,
                has_file: q.has_file,
                air_date_from: q.air_date_from,
                air_date_to: q.air_date_to,
            },
            page,
        )
        .await?;
    Ok(Json(Paginated {
        items: res.items.into_iter().map(Into::into).collect(),
        page: res.page,
        page_size: res.page_size,
        total: res.total,
        has_more: res.has_more,
        next_cursor: res.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/episodes/{id}",
    tag = "Media",
    params(
        ("id" = EpisodeId, Path, description = "Episode ID"),
        GetEpisodeQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Episode detail", body = EpisodeDetailResponse),
        (status = 400, description = "Invalid ID or query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_episode(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
    Query(q): Query<GetEpisodeQuery>,
) -> Result<Json<EpisodeDetailResponse>, ApiError> {
    let ep = state
        .runtime
        .catalog
        .get_episode(
            EpisodeId::new(id),
            q.version_target_id.map(VersionTargetId::new),
        )
        .await?;
    Ok(Json(ep.into()))
}
