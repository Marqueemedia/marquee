//! File import, manual import scan, release parsing, recycle bin cleanup, and import exclusion routes.
//!
//! Owns HTTP extraction, path-traversal and root-folder boundary checks, rate limiting, audit
//! logging, and delegation to `ImporterService`, `TargetService`, `AcquisitionService`, and `JobEngine`.
//! Does *not* query SeaORM directly or perform disk I/O inline.
//! Invariants: `trigger_recycle_bin_cleanup` requires interactive `SessionSystemSettings`;
//! `import_file` enforces `library.delete` on destructive modes and `queue.manage` on tracked downloads.

use super::*;
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryManage, RequireLibraryManageOrSystemSettings, RequireLibraryView,
    SessionSystemSettings,
};

#[derive(Debug, Clone, Copy, Default, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImportModeDto {
    #[default]
    Auto,
    HardlinkOrCopy,
    Copy,
    Move,
}

impl From<ImportModeDto> for ImportMode {
    fn from(m: ImportModeDto) -> Self {
        match m {
            ImportModeDto::Auto => Self::Auto,
            ImportModeDto::HardlinkOrCopy => Self::HardlinkOrCopy,
            ImportModeDto::Copy => Self::Copy,
            ImportModeDto::Move => Self::Move,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ImportFileBody {
    pub source_path: String,
    pub version_target_id: VersionTargetId,
    #[serde(default)]
    pub episode_ids: Vec<EpisodeId>,
    #[serde(default)]
    pub mode: ImportModeDto,
    #[serde(default = "default_true")]
    pub replace_existing: bool,
    pub tracked_download_id: Option<TrackedDownloadId>,
    pub source_title: Option<String>,
    pub protocol: Option<DownloadProtocol>,
    pub indexer_name: Option<String>,
    pub download_client_name: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportFileResultResponse {
    pub media_file: MediaFileResponse,
    pub destination_path: String,
    pub relative_path: String,
    pub transfer_outcome: String,
    pub is_upgrade: bool,
    pub replaced_files: Vec<String>,
    pub recycled_paths: Vec<String>,
    pub extra_files_imported: Vec<String>,
    pub activity_history_id: ActivityHistoryId,
}

impl From<ImportFileResult> for ImportFileResultResponse {
    fn from(v: ImportFileResult) -> Self {
        let outcome = match v.transfer_outcome {
            TransferOutcome::Hardlinked => "hardlinked",
            TransferOutcome::Reflinked => "reflinked",
            TransferOutcome::Copied => "copied",
            TransferOutcome::Moved => "moved",
            TransferOutcome::AlreadyInPlace => "already_in_place",
        };
        Self {
            media_file: v.media_file.into(),
            destination_path: v.destination_path.to_string_lossy().to_string(),
            relative_path: v.relative_path,
            transfer_outcome: outcome.to_string(),
            is_upgrade: v.is_upgrade,
            replaced_files: v.replaced_files,
            recycled_paths: v
                .recycled_paths
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            extra_files_imported: v.extra_files_imported,
            activity_history_id: v.activity_history_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ImportExclusionResponse {
    pub id: ImportExclusionId,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
    pub created_at: DateTime<Utc>,
}

impl From<ImportExclusionView> for ImportExclusionResponse {
    fn from(v: ImportExclusionView) -> Self {
        Self {
            id: v.id,
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            tvdb_id: v.tvdb_id,
            title: v.title,
            year: v.year,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct AddImportExclusionBody {
    pub media_type: MediaType,
    #[serde(default)]
    pub tmdb_id: Option<i32>,
    #[serde(default)]
    pub tvdb_id: Option<i32>,
    pub title: String,
    pub year: Option<i32>,
}


#[utoipa::path(
    post,
    path = "/media-management/import",
    tag = "MediaManagement",
    request_body = ImportFileBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "File imported into target", body = ImportFileResultResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn import_file(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<ImportFileBody>,
) -> Result<Json<ImportFileResultResponse>, ApiError> {
    if body.replace_existing
        || matches!(body.mode, ImportModeDto::Move | ImportModeDto::Auto)
    {
        principal.require_permission("library.delete")?;
    }
    if body.tracked_download_id.is_some() {
        principal.require_permission("queue.manage")?;
    }
    state
        .check_ops_rate_limit("media_management.import", principal.user_id)
        .await?;
    if body.episode_ids.len() > 500 {
        return Err(ApiError::BadRequest(
            "episode_ids cannot exceed 500 entries".to_string(),
        ));
    }
    if body.source_path.trim().is_empty()
        || body.source_path.len() > 4096
        || body.source_path.chars().any(char::is_control)
    {
        return Err(ApiError::BadRequest("Invalid source_path".to_string()));
    }
    let source_path = PathBuf::from(body.source_path.trim());
    if !source_path.is_absolute() {
        return Err(ApiError::BadRequest(
            "source_path must be an absolute path".to_string(),
        ));
    }
    if body.source_path.split(['/', '\\']).any(|seg| seg == "..")
        || source_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ApiError::BadRequest(
            "source_path must not contain '..' segments".to_string(),
        ));
    }
    ensure_path_within_configured_roots(
        &state,
        &principal,
        &source_path,
        "Importing files outside configured library root folders or download path mappings requires system.settings permission",
    )
    .await?;
    if let Some(td_id) = body.tracked_download_id {
        let exists = state
            .runtime
            .acquisition
            .tracked_download_exists(td_id)
            .await?;
        if !exists {
            return Err(marquee_core::CoreError::NotFound(format!(
                "Tracked download {} not found",
                td_id.as_i64()
            ))
            .into());
        }
    }
    let target_id = body.version_target_id;
    let mode_label = match body.mode {
        ImportModeDto::Auto => "auto",
        ImportModeDto::HardlinkOrCopy => "hardlink_or_copy",
        ImportModeDto::Copy => "copy",
        ImportModeDto::Move => "move",
    };
    let tracked_download_id_audit = body.tracked_download_id.map(TrackedDownloadId::as_i64);
    let replace_existing = body.replace_existing;
    let req = ImportFileRequest {
        source_path,
        version_target_id: target_id,
        episode_ids: body.episode_ids,
        mode: body.mode.into(),
        replace_existing,
        tracked_download_id: body.tracked_download_id,
        source_title: body.source_title,
        protocol: body.protocol,
        indexer_name: body.indexer_name,
        download_client_name: body.download_client_name,
    };
    // Detach execution onto `state.runtime.tasks` so Axum's 120s HTTP timeout or a client
    // disconnect cannot drop `import_file` mid-transfer without committing or rolling back disk.
    let (tx, rx) = tokio::sync::oneshot::channel();
    let state_task = Arc::clone(&state);
    let principal_user_id = principal.user_id;
    let ctx_task = ctx.clone();
    state.runtime.tasks.spawn(async move {
        let result = state_task.runtime.importer.import_file(req).await;
        if let Ok(ref res) = result {
            let outcome_label = match res.transfer_outcome {
                TransferOutcome::Hardlinked => "hardlinked",
                TransferOutcome::Reflinked => "reflinked",
                TransferOutcome::Copied => "copied",
                TransferOutcome::Moved => "moved",
                TransferOutcome::AlreadyInPlace => "already_in_place",
            };
            state_task
                .record_audit(
                    Some(principal_user_id),
                    "media_management.file_imported",
                    None,
                    &ctx_task,
                    json!({
                        "version_target_id": target_id.as_i64(),
                        "relative_path": res.relative_path,
                        "replace_existing": replace_existing,
                        "mode": mode_label,
                        "tracked_download_id": tracked_download_id_audit,
                        "transfer_outcome": outcome_label,
                        "replaced_count": res.replaced_files.len(),
                        "is_upgrade": res.is_upgrade,
                    }),
                )
                .await;
        }
        let _ = tx.send(result);
    });
    let res = rx
        .await
        .map_err(|_| ApiError::Internal(anyhow::anyhow!("Import task terminated unexpectedly")))??;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/media-management/recycle-bin/cleanup",
    tag = "MediaManagement",
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Recycle bin cleanup job queued", body = AsyncJobAcceptedResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn trigger_recycle_bin_cleanup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettings(principal): SessionSystemSettings,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    state
        .check_ops_rate_limit("media_management.recycle_bin_cleanup", principal.user_id)
        .await?;
    let mm_cfg = state
        .runtime
        .importer
        .get_media_management_config()
        .await?;
    if mm_cfg.read_only_mode {
        return Err(ApiError::Forbidden(
            "Read-Only Safe Mode is enabled; recycle bin cleanup is blocked".to_string(),
        ));
    }
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_RECYCLE_BIN_CLEANUP.to_string(),
            queue_class: QueueClass::DiskIo,
            dedup_key: Some(DEDUP_RECYCLE_BIN_CLEANUP.to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 1,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.recycle_bin_cleanup_queued",
            None,
            &ctx,
            json!({ "job_id": enqueued.job_id.as_i64() }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[utoipa::path(
    get,
    path = "/media-management/exclusions",
    tag = "MediaManagement",
    params(PageRequest),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated import exclusions", body = Paginated<ImportExclusionResponse>),
        (status = 400, description = "Invalid query", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_exclusions(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManageOrSystemSettings(_principal): RequireLibraryManageOrSystemSettings,
    Query(page): Query<PageRequest>,
) -> Result<Json<Paginated<ImportExclusionResponse>>, ApiError> {
    let rows = state.runtime.targets.list_import_exclusions(page).await?;
    Ok(Json(Paginated {
        items: rows.items.into_iter().map(Into::into).collect(),
        page: rows.page,
        page_size: rows.page_size,
        total: rows.total,
        has_more: rows.has_more,
        next_cursor: rows.next_cursor,
    }))
}

#[utoipa::path(
    post,
    path = "/media-management/exclusions",
    tag = "MediaManagement",
    request_body = AddImportExclusionBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Import exclusion added", body = ImportExclusionResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn add_exclusion(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<AddImportExclusionBody>,
) -> Result<(StatusCode, Json<ImportExclusionResponse>), ApiError> {
    state
        .check_interactive_rate_limit("media_management.exclusion_write", principal.user_id)
        .await?;
    let saved = state
        .runtime
        .targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type: body.media_type,
            tmdb_id: body.tmdb_id,
            tvdb_id: body.tvdb_id,
            title: body.title,
            year: body.year,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.exclusion_added",
            None,
            &ctx,
            json!({
                "exclusion_id": saved.id.as_i64(),
                "media_type": saved.media_type,
                "tmdb_id": saved.tmdb_id,
                "tvdb_id": saved.tvdb_id,
                "title": saved.title,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    delete,
    path = "/media-management/exclusions/{id}",
    tag = "MediaManagement",
    params(("id" = ImportExclusionId, Path, description = "Import exclusion ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Import exclusion removed"),
        (status = 400, description = "Invalid ID", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_exclusion(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("media_management.exclusion_write", principal.user_id)
        .await?;
    state
        .runtime
        .targets
        .remove_import_exclusion(ImportExclusionId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "media_management.exclusion_deleted",
            None,
            &ctx,
            json!({ "exclusion_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ManualImportScanBody {
    pub folder: String,
    pub version_target_id: Option<VersionTargetId>,
    #[serde(default = "default_true_scan")]
    pub filter_existing_files: bool,
}

fn default_true_scan() -> bool {
    true
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ManualImportCandidateResponse {
    pub path: String,
    pub relative_path: String,
    pub name: String,
    pub size_bytes: u64,
    pub quality: String,
    pub parsed_title: String,
    pub parsed_year: Option<i32>,
    pub parsed_season: Option<i32>,
    pub parsed_episodes: Vec<i32>,
    pub parsed_absolute_episode: Option<i32>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub release_group: Option<String>,
    pub media_item_id: Option<marquee_domain::MediaItemId>,
    pub media_title: Option<String>,
    pub version_target_id: Option<VersionTargetId>,
    pub episode_ids: Vec<EpisodeId>,
    pub rejections: Vec<String>,
}

impl From<marquee_core::ManualImportCandidateView> for ManualImportCandidateResponse {
    fn from(v: marquee_core::ManualImportCandidateView) -> Self {
        let parsed_episodes = if !v.parsed.episodes.is_empty() {
            v.parsed.episodes
        } else {
            v.parsed.episode.into_iter().collect()
        };
        Self {
            path: v.path,
            relative_path: v.relative_path,
            name: v.name,
            size_bytes: v.size_bytes,
            quality: v.quality,
            parsed_title: v.parsed.title,
            parsed_year: v.parsed.year,
            parsed_season: v.parsed.season,
            parsed_episodes,
            parsed_absolute_episode: v.parsed.absolute_episode,
            resolution: v.parsed.resolution,
            video_codec: v.parsed.video_codec,
            audio_codec: v.parsed.audio_codec,
            release_group: v.parsed.release_group,
            media_item_id: v.media_item_id,
            media_title: v.media_title,
            version_target_id: v.version_target_id,
            episode_ids: v.episode_ids,
            rejections: v.rejections,
        }
    }
}

#[utoipa::path(
    post,
    path = "/media-management/import/scan",
    tag = "MediaManagement",
    request_body = ManualImportScanBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Read-only scan of folder for manual import candidates", body = [ManualImportCandidateResponse]),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Path or version target not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn scan_manual_import(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<ManualImportScanBody>,
) -> Result<Json<Vec<ManualImportCandidateResponse>>, ApiError> {
    state
        .check_ops_rate_limit("media_management.import_scan", principal.user_id)
        .await?;
    let trimmed = body.folder.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
        return Err(ApiError::validation("folder", "Invalid folder path"));
    }
    let folder_path = PathBuf::from(trimmed);
    if !folder_path.is_absolute() {
        return Err(ApiError::validation(
            "folder",
            "folder must be an absolute path",
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..")
        || folder_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ApiError::validation(
            "folder",
            "folder must not contain '..' segments",
        ));
    }
    ensure_path_within_configured_roots(
        &state,
        &principal,
        &folder_path,
        "Scanning folders outside configured library root folders or download path mappings requires system.settings permission",
    )
    .await?;
    let items = state
        .runtime
        .importer
        .scan_manual_import(
            &folder_path,
            body.version_target_id,
            body.filter_existing_files,
        )
        .await?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ParseReleaseBody {
    pub title: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ParseReleaseResponse {
    pub raw_title: String,
    pub title: String,
    pub year: Option<i32>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub episodes: Vec<i32>,
    pub absolute_episode: Option<i32>,
    pub air_date: Option<String>,
    pub quality: String,
    pub resolution: Option<String>,
    pub quality_source: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_channels: Option<String>,
    pub edition: Option<String>,
    pub release_group: Option<String>,
    pub languages: Vec<String>,
    pub is_batch: bool,
    pub dual_audio: bool,
    pub bit_depth: Option<u8>,
}

#[utoipa::path(
    post,
    path = "/releases/parse",
    tag = "MediaManagement",
    request_body = ParseReleaseBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Parsed release metadata and resolved quality tier", body = ParseReleaseResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn parse_release_title(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    JsonObject(body): JsonObject<ParseReleaseBody>,
) -> Result<Json<ParseReleaseResponse>, ApiError> {
    state
        .check_interactive_rate_limit("releases.parse", principal.user_id)
        .await?;
    let raw = body.title.trim();
    if raw.is_empty() || raw.chars().count() > 1024 {
        return Err(ApiError::validation(
            "title",
            "title must be between 1 and 1024 characters",
        ));
    }
    let parsed = marquee_domain::parser::parse_release_name(raw);
    let quality = marquee_domain::quality::resolve_quality_name(&parsed);
    Ok(Json(ParseReleaseResponse {
        raw_title: raw.to_string(),
        title: parsed.title,
        year: parsed.year,
        season: parsed.season,
        episode: parsed.episode,
        episodes: parsed.episodes,
        absolute_episode: parsed.absolute_episode,
        air_date: parsed.air_date,
        quality,
        resolution: parsed.resolution,
        quality_source: parsed.quality_source,
        video_codec: parsed.video_codec,
        hdr_format: parsed.hdr_format,
        audio_codec: parsed.audio_codec,
        audio_channels: parsed.audio_channels,
        edition: parsed.edition,
        release_group: parsed.release_group,
        languages: parsed.languages,
        is_batch: parsed.is_batch,
        dual_audio: parsed.dual_audio,
        bit_depth: parsed.bit_depth,
    }))
}

