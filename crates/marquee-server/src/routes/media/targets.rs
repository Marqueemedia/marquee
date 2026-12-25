//! Version targets, monitoring, bulk edit, and tracked media file HTTP routes (`/targets/*`, `/files/*`, `/episodes/monitoring`).
//!
//! Delegates target CRUD, cross-library moves, monitoring toggles, bulk edits, and file management
//! to `marquee-core::targets` and records audit events on destructive or bulk actions.
//! Invariants: reads require `library.view`; mutations require `library.manage`; deletions require `library.delete`.

use std::path::{Component, Path as FsPath};
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::jobs::{target_move_dedup_key, target_search_dedup_key};
use marquee_core::{
    BulkUpdateTargetsInput, CreateVersionTargetInput, EnqueueJobRequest, JOB_TARGET_MOVE,
    JOB_TARGET_SEARCH, MediaFileListFilter, MediaFileView, MoveTargetRequest, TargetEpisodeView,
    TargetListFilter, UpdateMediaFileInput, UpdateVersionTargetInput, VersionTargetDetail,
    VersionTargetSummary,
};
use marquee_db::{PageRequest, Paginated};
use marquee_domain::{
    EpisodeId, LibraryId, MediaFileId, MediaItemId, MinimumAvailability, MonitorPreset,
    QualityProfileId, QueueClass, RootFolderId, RoutingMode, RoutingRuleId, SourceKind, TagId,
    VersionTargetId,
};

use super::{
    MAX_EPISODE_IDS, MAX_TAG_IDS, MAX_TARGET_IDS, default_true, deserialize_double_option,
    validate_vec_bound,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::middleware::{RequireLibraryManage};
use crate::proxy::RequestContext;
use crate::routes::jobs::AsyncJobAcceptedResponse;
use crate::routes::routing::{MoveCollisionActionBody, RoutingSuggestionResponse};

fn default_target_label() -> String {
    "Default".to_string()
}

fn default_monitor_preset() -> MonitorPreset {
    MonitorPreset::All
}

fn default_min_avail() -> MinimumAvailability {
    MinimumAvailability::Released
}

fn default_source_kind() -> SourceKind {
    SourceKind::Manual
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetSummaryResponse {
    pub id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    pub monitored: bool,
    pub monitor_preset: MonitorPreset,
    pub monitor_new_items: marquee_domain::MonitorNewItems,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    pub minimum_availability: MinimumAvailability,
    pub use_season_folders: bool,
    pub source_kind: SourceKind,
    pub file_count: i32,
    pub total_size_bytes: i64,
    pub monitored_episode_count: i32,
    pub available_episode_count: i32,
    pub missing_monitored_count: i32,
    pub best_resolution: Option<String>,
    pub best_hdr: Option<String>,
    pub cutoff_met: bool,
    pub routing_mode: RoutingMode,
    pub routed_by_rule_id: Option<RoutingRuleId>,
    pub tag_ids: Vec<TagId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<VersionTargetSummary> for VersionTargetSummaryResponse {
    fn from(v: VersionTargetSummary) -> Self {
        Self {
            id: v.id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            root_folder_id: v.root_folder_id,
            label: v.label,
            folder_path: v.folder_path,
            quality_profile_id: v.quality_profile_id,
            monitored: v.monitored,
            monitor_preset: v.monitor_preset,
            monitor_new_items: v.monitor_new_items,
            edition: v.edition,
            preferred_language: v.preferred_language,
            minimum_availability: v.minimum_availability,
            use_season_folders: v.use_season_folders,
            source_kind: v.source_kind,
            file_count: v.file_count,
            total_size_bytes: v.total_size_bytes,
            monitored_episode_count: v.monitored_episode_count,
            available_episode_count: v.available_episode_count,
            missing_monitored_count: v.missing_monitored_count,
            best_resolution: v.best_resolution,
            best_hdr: v.best_hdr,
            cutoff_met: v.cutoff_met,
            routing_mode: v.routing_mode,
            routed_by_rule_id: v.routed_by_rule_id,
            tag_ids: v.tag_ids,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TargetEpisodeResponse {
    pub episode_id: EpisodeId,
    pub season_number: i32,
    pub episode_number: i32,
    pub monitored: bool,
    pub has_file: bool,
    pub cutoff_met: bool,
}

impl From<TargetEpisodeView> for TargetEpisodeResponse {
    fn from(v: TargetEpisodeView) -> Self {
        Self {
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            monitored: v.monitored,
            has_file: v.has_file,
            cutoff_met: v.cutoff_met,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MediaFileResponse {
    pub id: MediaFileId,
    pub version_target_id: VersionTargetId,
    pub relative_path: String,
    pub size_bytes: i64,
    pub part_number: Option<i32>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub audio_languages: Option<String>,
    pub subtitle_languages: Option<String>,
    pub release_group: Option<String>,
    pub quality_source: Option<String>,
    pub quality_tier: Option<String>,
    pub custom_format_score: Option<i32>,
    pub edition: Option<String>,
    pub original_filename: Option<String>,
    pub indexer_flags: Vec<String>,
    pub revision: Option<String>,
    pub media_info_json: Option<String>,
    pub episode_ids: Vec<EpisodeId>,
    pub discovered_at: DateTime<Utc>,
}

impl From<MediaFileView> for MediaFileResponse {
    fn from(v: MediaFileView) -> Self {
        Self {
            id: v.id,
            version_target_id: v.version_target_id,
            relative_path: v.relative_path,
            size_bytes: v.size_bytes,
            part_number: v.part_number,
            resolution: v.resolution,
            video_codec: v.video_codec,
            hdr_format: v.hdr_format,
            audio_codec: v.audio_codec,
            audio_channels: v.audio_channels,
            audio_languages: v.audio_languages,
            subtitle_languages: v.subtitle_languages,
            release_group: v.release_group,
            quality_source: v.quality_source,
            quality_tier: v.quality_tier,
            custom_format_score: v.custom_format_score,
            edition: v.edition,
            original_filename: v.original_filename,
            indexer_flags: v.indexer_flags,
            revision: v.revision,
            media_info_json: v.media_info_json,
            episode_ids: v.episode_ids,
            discovered_at: v.discovered_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VersionTargetDetailResponse {
    pub summary: VersionTargetSummaryResponse,
    pub files: Vec<MediaFileResponse>,
    pub episodes: Vec<TargetEpisodeResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_suggestion: Option<RoutingSuggestionResponse>,
}

impl From<VersionTargetDetail> for VersionTargetDetailResponse {
    fn from(v: VersionTargetDetail) -> Self {
        Self {
            summary: v.summary.into(),
            files: v.files.into_iter().map(Into::into).collect(),
            episodes: v.episodes.into_iter().map(Into::into).collect(),
            routing_suggestion: v.routing_suggestion.map(Into::into),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateTargetBody {
    pub library_id: LibraryId,
    pub root_folder_id: RootFolderId,
    #[serde(default = "default_target_label")]
    pub label: String,
    pub folder_path: String,
    pub quality_profile_id: Option<QualityProfileId>,
    #[serde(default = "default_true")]
    pub monitored: bool,
    #[serde(default = "default_monitor_preset")]
    pub monitor_preset: MonitorPreset,
    #[serde(default)]
    pub monitor_new_items: marquee_domain::MonitorNewItems,
    pub edition: Option<String>,
    pub preferred_language: Option<String>,
    #[serde(default = "default_min_avail")]
    pub minimum_availability: MinimumAvailability,
    #[serde(default = "default_true")]
    pub use_season_folders: bool,
    #[serde(default = "default_source_kind")]
    pub source_kind: SourceKind,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub inherit_library_defaults: bool,
    /// When true and the created target is monitored, enqueues a background `target_search` job.
    #[serde(default)]
    pub search_on_add: bool,
    #[serde(default)]
    pub routing_mode: Option<RoutingMode>,
    #[serde(default)]
    pub routed_by_rule_id: Option<RoutingRuleId>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateTargetBody {
    pub label: Option<String>,
    pub folder_path: Option<String>,
    pub root_folder_id: Option<RootFolderId>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub monitored: Option<bool>,
    pub monitor_preset: Option<MonitorPreset>,
    pub monitor_new_items: Option<marquee_domain::MonitorNewItems>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub edition: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub preferred_language: Option<Option<String>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub use_season_folders: Option<bool>,
    pub tag_ids: Option<Vec<TagId>>,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MoveTargetBody {
    pub dest_library_id: LibraryId,
    pub dest_root_folder_id: RootFolderId,
    pub dest_folder_path: Option<String>,
    pub new_label: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub new_edition: Option<Option<String>>,
    pub new_tag_ids: Option<Vec<TagId>>,
    #[serde(default = "default_true")]
    pub move_files: bool,
    #[serde(default)]
    pub collision_action: MoveCollisionActionBody,
    pub routing_mode: Option<RoutingMode>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<RoutingRuleId>)]
    pub routed_by_rule_id: Option<Option<RoutingRuleId>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyMonitorPresetBody {
    pub preset: MonitorPreset,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetSeasonMonitoringBody {
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SetEpisodesMonitoringBody {
    pub version_target_id: VersionTargetId,
    pub episode_ids: Vec<EpisodeId>,
    pub monitored: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkEditTargetsBody {
    pub target_ids: Vec<VersionTargetId>,
    pub label: Option<String>,
    pub monitored: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<QualityProfileId>)]
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub root_folder_id: Option<RootFolderId>,
    pub minimum_availability: Option<MinimumAvailability>,
    #[serde(default)]
    pub add_tag_ids: Vec<TagId>,
    #[serde(default)]
    pub remove_tag_ids: Vec<TagId>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListTargetsQuery {
    pub library_id: Option<i64>,
    pub media_item_id: Option<i64>,
    pub monitored: Option<bool>,
    #[serde(default)]
    pub wanted_missing: bool,
    #[serde(default)]
    pub wanted_cutoff: bool,
    pub tag_id: Option<i64>,
    pub quality_profile_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct DeleteTargetQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub add_import_exclusion: bool,
}

#[utoipa::path(
    post,
    path = "/media/{id}/targets",
    tag = "Targets",
    params(("id" = MediaItemId, Path, description = "Media item ID")),
    request_body = CreateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Version target created", body = VersionTargetDetailResponse)
    )
)]
async fn create_target(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<CreateTargetBody>,
) -> Result<(StatusCode, Json<VersionTargetDetailResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    validate_vec_bound("tag_ids", body.tag_ids.len(), MAX_TAG_IDS)?;
    let target = state
        .runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: MediaItemId::new(id),
                library_id: body.library_id,
                root_folder_id: body.root_folder_id,
                label: body.label,
                folder_path: body.folder_path,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                monitor_new_items: body.monitor_new_items,
                edition: body.edition,
                preferred_language: body.preferred_language,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                source_kind: body.source_kind,
                tag_ids: body.tag_ids,
                inherit_library_defaults: body.inherit_library_defaults,
            },
            body.routing_mode.unwrap_or(RoutingMode::Auto),
            body.routed_by_rule_id,
        )
        .await?;

    if body.search_on_add && target.summary.monitored && principal.has_permission("queue.manage") {
        let target_id = target.summary.id;
        if let Err(err) = state
            .runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_TARGET_SEARCH.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(target_search_dedup_key(target_id.as_i64())),
                priority: 10,
                payload: json!({ "version_target_id": target_id.as_i64() }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await
        {
            tracing::warn!(
                version_target_id = %target_id,
                error = %err,
                "failed enqueuing search_on_add target_search job"
            );
        }
    }

    Ok((StatusCode::CREATED, Json(target.into())))
}

#[utoipa::path(
    get,
    path = "/targets",
    tag = "Targets",
    params(ListTargetsQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated version targets", body = Paginated<VersionTargetSummaryResponse>)
    )
)]
async fn list_targets(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListTargetsQuery>,
) -> Result<Json<Paginated<VersionTargetSummaryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .targets
        .list_targets(
            TargetListFilter {
                library_id: q.library_id.map(LibraryId::new),
                media_item_id: q.media_item_id.map(MediaItemId::new),
                monitored: q.monitored,
                wanted_missing: q.wanted_missing,
                wanted_cutoff: q.wanted_cutoff,
                tag_id: q.tag_id.map(TagId::new),
                quality_profile_id: q.quality_profile_id.map(QualityProfileId::new),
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
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target detail", body = VersionTargetDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_target(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let target = state
        .runtime
        .targets
        .get_target(VersionTargetId::new(id))
        .await?;
    Ok(Json(target.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = UpdateTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Version target updated", body = VersionTargetDetailResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_target(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<UpdateTargetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    if let Some(ref tags) = body.tag_ids {
        validate_vec_bound("tag_ids", tags.len(), MAX_TAG_IDS)?;
    }
    let updated = state
        .runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                label: body.label,
                folder_path: body.folder_path,
                root_folder_id: body.root_folder_id,
                quality_profile_id: body.quality_profile_id,
                monitored: body.monitored,
                monitor_preset: body.monitor_preset,
                monitor_new_items: body.monitor_new_items,
                edition: body.edition,
                preferred_language: body.preferred_language,
                minimum_availability: body.minimum_availability,
                use_season_folders: body.use_season_folders,
                tag_ids: body.tag_ids,
                routing_mode: body.routing_mode,
                routed_by_rule_id: body.routed_by_rule_id,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/targets/{id}/move",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = MoveTargetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 202, description = "Target move job queued", body = AsyncJobAcceptedResponse),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn move_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<MoveTargetBody>,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    if let Some(ref tags) = body.new_tag_ids {
        validate_vec_bound("new_tag_ids", tags.len(), MAX_TAG_IDS)?;
    }
    if let Some(ref dest_path) = body.dest_folder_path
        && (dest_path.chars().any(char::is_control)
            || FsPath::new(dest_path)
                .components()
                .any(|c| matches!(c, Component::ParentDir)))
    {
        return Err(ApiError::validation(
            "dest_folder_path",
            "dest_folder_path must not contain control characters or '..' traversal segments",
        ));
    }

    let target_id = VersionTargetId::new(id);
    if let MoveCollisionActionBody::ReplaceExisting { replace_target_id } = &body.collision_action {
        principal.require_permission("library.delete")?;
        if *replace_target_id == target_id {
            return Err(ApiError::validation(
                "collision_action",
                "replace_target_id cannot be the same as the source target ID",
            ));
        }
    }

    // Ensure the target exists before enqueueing background work.
    let target = state.runtime.targets.get_target(target_id).await?;

    let cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if cfg.read_only_mode {
        if body.move_files && !target.files.is_empty() {
            return Err(marquee_core::CoreError::Forbidden(
                "Cannot move files on disk while read_only_mode is enabled".to_string(),
            )
            .into());
        }
        if let MoveCollisionActionBody::ReplaceExisting { replace_target_id } =
            &body.collision_action
        {
            let rep = state.runtime.targets.get_target(*replace_target_id).await?;
            if !rep.files.is_empty() {
                return Err(marquee_core::CoreError::Forbidden(
                    "Cannot replace existing target files while read_only_mode is enabled"
                        .to_string(),
                )
                .into());
            }
        }
    }

    let dest_library_id = body.dest_library_id;
    let dest_root_folder_id = body.dest_root_folder_id;
    let move_files = body.move_files;
    let move_req = MoveTargetRequest {
        version_target_id: target_id,
        dest_library_id: body.dest_library_id,
        dest_root_folder_id: body.dest_root_folder_id,
        dest_folder_path: body.dest_folder_path,
        new_label: body.new_label,
        new_edition: body.new_edition,
        new_tag_ids: body.new_tag_ids,
        move_files: body.move_files,
        collision_action: body.collision_action.into(),
        routing_mode: body.routing_mode,
        routed_by_rule_id: body.routed_by_rule_id,
    };

    let payload = serde_json::to_value(&move_req)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("serialize target_move payload: {e}")))?;

    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_TARGET_MOVE.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(target_move_dedup_key(id)),
            priority: 10,
            payload,
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;

    state
        .record_audit(
            Some(principal.user_id),
            "media.target_move_queued",
            None,
            &ctx,
            json!({
                "target_id": id,
                "dest_library_id": dest_library_id.as_i64(),
                "dest_root_folder_id": dest_root_folder_id.as_i64(),
                "move_files": move_files,
                "job_id": enqueued.job_id.as_i64(),
            }),
        )
        .await;

    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    delete,
    path = "/targets/{id}",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        DeleteTargetQuery
    ),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Version target deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_target(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<DeleteTargetQuery>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.delete")?;
    state
        .runtime
        .targets
        .delete_target(
            VersionTargetId::new(id),
            q.delete_files,
            q.add_import_exclusion,
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.target_deleted",
            None,
            &ctx,
            json!({
                "target_id": id,
                "delete_files": q.delete_files,
                "add_import_exclusion": q.add_import_exclusion,
            }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/monitoring",
    tag = "Targets",
    params(("id" = VersionTargetId, Path, description = "Version target ID")),
    request_body = ApplyMonitorPresetBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Monitor preset applied", body = VersionTargetDetailResponse)
    )
)]
async fn apply_target_monitor_preset(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<ApplyMonitorPresetBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .apply_monitor_preset(VersionTargetId::new(id), body.preset)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/targets/{id}/seasons/{season_number}/monitoring",
    tag = "Targets",
    params(
        ("id" = VersionTargetId, Path, description = "Version target ID"),
        ("season_number" = i32, Path, description = "Season number")
    ),
    request_body = SetSeasonMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Season episodes monitoring updated", body = VersionTargetDetailResponse)
    )
)]
async fn set_season_monitoring(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path((id, season_number)): Path<(i64, i32)>,
    Json(body): Json<SetSeasonMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .set_season_monitoring(VersionTargetId::new(id), season_number, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    patch,
    path = "/episodes/monitoring",
    tag = "Targets",
    request_body = SetEpisodesMonitoringBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Episode monitoring updated", body = VersionTargetDetailResponse)
    )
)]
async fn set_episodes_monitoring(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<SetEpisodesMonitoringBody>,
) -> Result<Json<VersionTargetDetailResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    validate_vec_bound("episode_ids", body.episode_ids.len(), MAX_EPISODE_IDS)?;
    let updated = state
        .runtime
        .targets
        .set_episode_monitoring(body.version_target_id, &body.episode_ids, body.monitored)
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/targets/bulk-edit",
    tag = "Targets",
    request_body = BulkEditTargetsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Targets updated in bulk", body = [VersionTargetSummaryResponse])
    )
)]
async fn bulk_edit_targets(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<BulkEditTargetsBody>,
) -> Result<Json<Vec<VersionTargetSummaryResponse>>, ApiError> {
    principal.require_permission("library.manage")?;
    validate_vec_bound("target_ids", body.target_ids.len(), MAX_TARGET_IDS)?;
    validate_vec_bound("add_tag_ids", body.add_tag_ids.len(), MAX_TAG_IDS)?;
    validate_vec_bound("remove_tag_ids", body.remove_tag_ids.len(), MAX_TAG_IDS)?;
    let requested_count = body.target_ids.len();
    let updated = state
        .runtime
        .targets
        .bulk_update_targets(BulkUpdateTargetsInput {
            target_ids: body.target_ids,
            label: body.label,
            monitored: body.monitored,
            quality_profile_id: body.quality_profile_id,
            root_folder_id: body.root_folder_id,
            minimum_availability: body.minimum_availability,
            add_tag_ids: body.add_tag_ids,
            remove_tag_ids: body.remove_tag_ids,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.targets_bulk_edited",
            None,
            &ctx,
            json!({
                "requested_count": requested_count,
                "updated_count": updated.len(),
            }),
        )
        .await;
    Ok(Json(updated.into_iter().map(Into::into).collect()))
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct ListFilesQuery {
    pub media_item_id: Option<i64>,
    pub version_target_id: Option<i64>,
    pub episode_id: Option<i64>,
    pub library_id: Option<i64>,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMediaFileBody {
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub quality_tier: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub quality_source: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub resolution: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub edition: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub release_group: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub audio_languages: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub subtitle_languages: Option<Option<String>>,
}

#[utoipa::path(
    get,
    path = "/files",
    tag = "Files",
    params(ListFilesQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated tracked media files", body = Paginated<MediaFileResponse>)
    )
)]
async fn list_media_files(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<ListFilesQuery>,
) -> Result<Json<Paginated<MediaFileResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let page = PageRequest {
        page: q.page,
        page_size: q.page_size,
    };
    let res = state
        .runtime
        .targets
        .list_files(
            MediaFileListFilter {
                media_item_id: q.media_item_id.map(MediaItemId::new),
                version_target_id: q.version_target_id.map(VersionTargetId::new),
                episode_id: q.episode_id.map(EpisodeId::new),
                library_id: q.library_id.map(LibraryId::new),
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
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked media file detail", body = MediaFileResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn get_media_file(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let file = state
        .runtime
        .targets
        .get_file(MediaFileId::new(id))
        .await?;
    Ok(Json(file.into()))
}

#[utoipa::path(
    patch,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    request_body = UpdateMediaFileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Tracked media file metadata updated and rollups recomputed", body = MediaFileResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn update_media_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<UpdateMediaFileBody>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    let updated = state
        .runtime
        .targets
        .update_file(
            MediaFileId::new(id),
            UpdateMediaFileInput {
                quality_tier: body.quality_tier,
                quality_source: body.quality_source,
                resolution: body.resolution,
                edition: body.edition,
                release_group: body.release_group,
                audio_languages: body.audio_languages,
                subtitle_languages: body.subtitle_languages,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_updated",
            None,
            &ctx,
            json!({ "media_file_id": id }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/files/{id}",
    tag = "Files",
    params(("id" = MediaFileId, Path, description = "Media file ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Media file deleted from disk or moved to recycle bin and rollups updated", body = MediaFileResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn delete_media_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<MediaFileResponse>, ApiError> {
    principal.require_permission("library.delete")?;
    let removed = state
        .runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media.file_deleted",
            None,
            &ctx,
            json!({
                "media_file_id": id,
                "relative_path": removed.relative_path,
            }),
        )
        .await;
    Ok(Json(removed.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(create_target))
        .routes(routes!(list_targets))
        .routes(routes!(bulk_edit_targets))
        .routes(routes!(get_target, update_target, delete_target))
        .routes(routes!(move_target))
        .routes(routes!(apply_target_monitor_preset))
        .routes(routes!(set_season_monitoring))
        .routes(routes!(set_episodes_monitoring))
        .routes(routes!(list_media_files))
        .routes(routes!(get_media_file, update_media_file, delete_media_file))
}
