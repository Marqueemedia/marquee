//! Interactive Admin session-only HTTP routes for live Sonarr/Radarr Phase-1 migration.
//!
//! Owns `POST /system/migrations/arr/{inspect,preview,start}` and their `utoipa` OpenAPI DTOs,
//! delegating business logic to `marquee_core::ArrMigrationService`. Does *not* persist source
//! API keys or expose `/api/v3/*` compatibility shims.
//! Invariants: requires `AdminWebSessionSystemSettingsAndUsers` (rejecting API keys and mobile
//! tokens), enforces ops rate limits, parses string IDs safely (`400` on invalid/non-positive),
//! and records redacted audit logs without ever including `api_key`.

use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::StatusCode};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use marquee_core::{
    ArrConflictPolicy, ArrCutoverMode, ArrInspectRequest, ArrInspectResponse,
    ArrMigrationEntityDiff, ArrMigrationPlanRequest, ArrMigrationPreview, ArrMigrationScope,
    ArrMigrationStartResponse, ArrPhase2InfraCounts, ArrRootFolderMappingInput,
    redact_url_secrets,
};
use marquee_domain::{LibraryId, RootFolderId};
use marquee_integrations::arr_import::{ArrRootFolder, ArrSourceKind, ArrSystemStatus};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AdminWebSessionSystemSettingsAndUsers, ServerState};
use crate::proxy::RequestContext;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArrSourceKindDto {
    Radarr,
    Sonarr,
}

impl From<ArrSourceKindDto> for ArrSourceKind {
    fn from(v: ArrSourceKindDto) -> Self {
        match v {
            ArrSourceKindDto::Radarr => Self::Radarr,
            ArrSourceKindDto::Sonarr => Self::Sonarr,
        }
    }
}

impl From<ArrSourceKind> for ArrSourceKindDto {
    fn from(v: ArrSourceKind) -> Self {
        match v {
            ArrSourceKind::Radarr => Self::Radarr,
            ArrSourceKind::Sonarr => Self::Sonarr,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArrConflictPolicyDto {
    #[default]
    ReuseIdentical,
    PrefixWithSource,
    Skip,
}

impl From<ArrConflictPolicyDto> for ArrConflictPolicy {
    fn from(v: ArrConflictPolicyDto) -> Self {
        match v {
            ArrConflictPolicyDto::ReuseIdentical => Self::ReuseIdentical,
            ArrConflictPolicyDto::PrefixWithSource => Self::PrefixWithSource,
            ArrConflictPolicyDto::Skip => Self::Skip,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ArrCutoverModeDto {
    #[default]
    Normal,
    ImportUnmonitored,
    EnableReadOnlyMode,
}

impl ArrCutoverModeDto {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::ImportUnmonitored => "import_unmonitored",
            Self::EnableReadOnlyMode => "enable_read_only_mode",
        }
    }
}

impl From<ArrCutoverModeDto> for ArrCutoverMode {
    fn from(v: ArrCutoverModeDto) -> Self {
        match v {
            ArrCutoverModeDto::Normal => Self::Normal,
            ArrCutoverModeDto::ImportUnmonitored => Self::ImportUnmonitored,
            ArrCutoverModeDto::EnableReadOnlyMode => Self::EnableReadOnlyMode,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ArrMigrationScopeDto {
    pub import_catalog_and_files: bool,
    pub import_quality_and_cfs: bool,
    pub import_delay_and_release_profiles: bool,
    pub import_exclusions_and_blocklist: bool,
    pub import_remote_path_mappings: bool,
    pub import_naming_and_management: bool,
    pub enqueue_metadata_refresh: bool,
}

impl Default for ArrMigrationScopeDto {
    fn default() -> Self {
        let d = ArrMigrationScope::default();
        Self {
            import_catalog_and_files: d.import_catalog_and_files,
            import_quality_and_cfs: d.import_quality_and_cfs,
            import_delay_and_release_profiles: d.import_delay_and_release_profiles,
            import_exclusions_and_blocklist: d.import_exclusions_and_blocklist,
            import_remote_path_mappings: d.import_remote_path_mappings,
            import_naming_and_management: d.import_naming_and_management,
            enqueue_metadata_refresh: d.enqueue_metadata_refresh,
        }
    }
}

impl From<ArrMigrationScopeDto> for ArrMigrationScope {
    fn from(v: ArrMigrationScopeDto) -> Self {
        Self {
            import_catalog_and_files: v.import_catalog_and_files,
            import_quality_and_cfs: v.import_quality_and_cfs,
            import_delay_and_release_profiles: v.import_delay_and_release_profiles,
            import_exclusions_and_blocklist: v.import_exclusions_and_blocklist,
            import_remote_path_mappings: v.import_remote_path_mappings,
            import_naming_and_management: v.import_naming_and_management,
            enqueue_metadata_refresh: v.enqueue_metadata_refresh,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ArrRootFolderMappingBody {
    pub source_root_path: String,
    pub library_id: String,
    pub target_root_folder_id: Option<String>,
    pub create_target_root_path: Option<String>,
    pub path_prefix_from: Option<String>,
    pub path_prefix_to: Option<String>,
    pub version_label: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct ArrInspectBody {
    #[serde(default)]
    pub source_kind: Option<ArrSourceKindDto>,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

impl std::fmt::Debug for ArrInspectBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrInspectBody")
            .field("source_kind", &self.source_kind)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("allow_insecure_tls", &self.allow_insecure_tls)
            .finish()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct ArrMigrationPlanBody {
    #[serde(default)]
    pub source_kind: Option<ArrSourceKindDto>,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
    #[serde(default)]
    pub root_mappings: Vec<ArrRootFolderMappingBody>,
    #[serde(default)]
    pub conflict_policy: ArrConflictPolicyDto,
    #[serde(default)]
    pub cutover_mode: ArrCutoverModeDto,
    #[serde(default)]
    pub scope: ArrMigrationScopeDto,
}

impl std::fmt::Debug for ArrMigrationPlanBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArrMigrationPlanBody")
            .field("source_kind", &self.source_kind)
            .field("base_url", &redact_url_secrets(&self.base_url))
            .field("root_mappings", &self.root_mappings.len())
            .field("conflict_policy", &self.conflict_policy)
            .field("cutover_mode", &self.cutover_mode)
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrSystemStatusDto {
    pub app_name: String,
    pub instance_name: Option<String>,
    pub version: String,
    pub branch: Option<String>,
    pub os_name: Option<String>,
}

impl From<ArrSystemStatus> for ArrSystemStatusDto {
    fn from(s: ArrSystemStatus) -> Self {
        Self {
            app_name: s.app_name,
            instance_name: s.instance_name,
            version: s.version,
            branch: s.branch,
            os_name: s.os_name,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrRootFolderDto {
    pub id: i64,
    pub path: String,
    pub free_space: Option<i64>,
}

impl From<ArrRootFolder> for ArrRootFolderDto {
    fn from(r: ArrRootFolder) -> Self {
        Self {
            id: r.id,
            path: r.path,
            free_space: r.free_space,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrPhase2InfraCountsDto {
    pub download_clients: u64,
    pub indexers: u64,
    pub prowlarr_indexers: u64,
    pub notifications: u64,
    pub import_lists: u64,
}

impl From<ArrPhase2InfraCounts> for ArrPhase2InfraCountsDto {
    fn from(c: ArrPhase2InfraCounts) -> Self {
        Self {
            download_clients: c.download_clients,
            indexers: c.indexers,
            prowlarr_indexers: c.prowlarr_indexers,
            notifications: c.notifications,
            import_lists: c.import_lists,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrMigrationEntityDiffDto {
    pub to_create: u64,
    pub to_merge_or_reuse: u64,
    pub to_rename: u64,
    pub to_skip: u64,
}

impl From<ArrMigrationEntityDiff> for ArrMigrationEntityDiffDto {
    fn from(d: ArrMigrationEntityDiff) -> Self {
        Self {
            to_create: d.to_create,
            to_merge_or_reuse: d.to_merge_or_reuse,
            to_rename: d.to_rename,
            to_skip: d.to_skip,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrInspectResponseDto {
    pub source_kind: ArrSourceKindDto,
    pub status: ArrSystemStatusDto,
    pub root_folders: Vec<ArrRootFolderDto>,
    pub tags_count: u64,
    pub quality_definitions_count: u64,
    pub custom_formats_count: u64,
    pub quality_profiles_count: u64,
    pub delay_profiles_count: u64,
    pub release_profiles_count: u64,
    pub remote_path_mappings_count: u64,
    pub movies_count: u64,
    pub movie_files_count: u64,
    pub series_count: u64,
    pub episode_files_count: u64,
    pub collections_count: u64,
    pub exclusions_count: u64,
    pub blocklist_total: u64,
    pub phase2_infra: ArrPhase2InfraCountsDto,
    pub warnings: Vec<String>,
}

impl From<ArrInspectResponse> for ArrInspectResponseDto {
    fn from(r: ArrInspectResponse) -> Self {
        Self {
            source_kind: r.source_kind.into(),
            status: r.status.into(),
            root_folders: r.root_folders.into_iter().map(Into::into).collect(),
            tags_count: r.tags_count,
            quality_definitions_count: r.quality_definitions_count,
            custom_formats_count: r.custom_formats_count,
            quality_profiles_count: r.quality_profiles_count,
            delay_profiles_count: r.delay_profiles_count,
            release_profiles_count: r.release_profiles_count,
            remote_path_mappings_count: r.remote_path_mappings_count,
            movies_count: r.movies_count,
            movie_files_count: r.movie_files_count,
            series_count: r.series_count,
            episode_files_count: r.episode_files_count,
            collections_count: r.collections_count,
            exclusions_count: r.exclusions_count,
            blocklist_total: r.blocklist_total,
            phase2_infra: r.phase2_infra.into(),
            warnings: r.warnings,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrMigrationPreviewDto {
    pub source_kind: ArrSourceKindDto,
    pub status: ArrSystemStatusDto,
    pub tags: ArrMigrationEntityDiffDto,
    pub custom_formats: ArrMigrationEntityDiffDto,
    pub quality_profiles: ArrMigrationEntityDiffDto,
    pub delay_profiles: ArrMigrationEntityDiffDto,
    pub release_profiles: ArrMigrationEntityDiffDto,
    pub remote_path_mappings: ArrMigrationEntityDiffDto,
    pub collections: ArrMigrationEntityDiffDto,
    pub media_items: ArrMigrationEntityDiffDto,
    pub version_targets: ArrMigrationEntityDiffDto,
    pub media_files: ArrMigrationEntityDiffDto,
    pub exclusions: ArrMigrationEntityDiffDto,
    pub blocklist: ArrMigrationEntityDiffDto,
    pub phase2_infra: ArrPhase2InfraCountsDto,
    pub root_mapping_issues: Vec<String>,
    pub warnings: Vec<String>,
}

impl From<ArrMigrationPreview> for ArrMigrationPreviewDto {
    fn from(p: ArrMigrationPreview) -> Self {
        Self {
            source_kind: p.source_kind.into(),
            status: p.status.into(),
            tags: p.tags.into(),
            custom_formats: p.custom_formats.into(),
            quality_profiles: p.quality_profiles.into(),
            delay_profiles: p.delay_profiles.into(),
            release_profiles: p.release_profiles.into(),
            remote_path_mappings: p.remote_path_mappings.into(),
            collections: p.collections.into(),
            media_items: p.media_items.into(),
            version_targets: p.version_targets.into(),
            media_files: p.media_files.into(),
            exclusions: p.exclusions.into(),
            blocklist: p.blocklist.into(),
            phase2_infra: p.phase2_infra.into(),
            root_mapping_issues: p.root_mapping_issues,
            warnings: p.warnings,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ArrMigrationStartResponseDto {
    pub job_id: String,
    pub source_kind: ArrSourceKindDto,
}

impl From<ArrMigrationStartResponse> for ArrMigrationStartResponseDto {
    fn from(r: ArrMigrationStartResponse) -> Self {
        Self {
            job_id: r.job_id.as_i64().to_string(),
            source_kind: r.source_kind.into(),
        }
    }
}

fn parse_pos_id(raw: &str, field: &'static str) -> Result<i64, ApiError> {
    let trimmed = raw.trim();
    let parsed = trimmed
        .parse::<i64>()
        .map_err(|_| ApiError::validation(field, format!("Invalid positive ID '{trimmed}'")))?;
    if parsed <= 0 {
        return Err(ApiError::validation(field, format!("ID must be positive: '{trimmed}'")));
    }
    Ok(parsed)
}

fn parse_plan_request(body: ArrMigrationPlanBody) -> Result<ArrMigrationPlanRequest, ApiError> {
    if body.root_mappings.len() > marquee_core::arr_migration::MAX_ROOT_MAPPINGS {
        return Err(ApiError::validation(
            "root_mappings",
            format!(
                "Too many root folder mappings ({}); maximum is {}",
                body.root_mappings.len(),
                marquee_core::arr_migration::MAX_ROOT_MAPPINGS
            ),
        ));
    }
    let mut mappings = Vec::with_capacity(body.root_mappings.len());
    for m in body.root_mappings {
        let library_id = LibraryId::new(parse_pos_id(&m.library_id, "root_mappings.library_id")?);
        let target_root_folder_id = match m.target_root_folder_id {
            Some(ref s) if !s.trim().is_empty() => Some(RootFolderId::new(parse_pos_id(
                s,
                "root_mappings.target_root_folder_id",
            )?)),
            _ => None,
        };
        mappings.push(ArrRootFolderMappingInput {
            source_root_path: m.source_root_path,
            library_id,
            target_root_folder_id,
            create_target_root_path: m.create_target_root_path,
            path_prefix_from: m.path_prefix_from,
            path_prefix_to: m.path_prefix_to,
            version_label: m.version_label,
        });
    }
    Ok(ArrMigrationPlanRequest {
        source_kind: body.source_kind.map(Into::into),
        base_url: body.base_url,
        api_key: SecretString::from(body.api_key),
        allow_insecure_tls: body.allow_insecure_tls,
        root_mappings: mappings,
        conflict_policy: body.conflict_policy.into(),
        cutover_mode: body.cutover_mode.into(),
        scope: body.scope.into(),
    })
}

#[utoipa::path(
    post,
    path = "/system/migrations/arr/inspect",
    tag = "System",
    request_body = ArrInspectBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Source Sonarr/Radarr inventory snapshot", body = ArrInspectResponseDto),
        (status = 400, description = "Invalid URL or API key", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive Admin web session with system.settings and system.users", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 502, description = "Upstream source unreachable", body = ErrorEnvelope)
    )
)]
pub(super) async fn inspect_arr_source(
    State(state): State<Arc<ServerState>>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Json(body): Json<ArrInspectBody>,
) -> Result<Json<ArrInspectResponseDto>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    state
        .check_ops_rate_limit("system.arr_migration", principal.user_id)
        .await?;
    let res = state
        .runtime
        .arr_migration
        .inspect(ArrInspectRequest {
            source_kind: body.source_kind.map(Into::into),
            base_url: body.base_url,
            api_key: SecretString::from(body.api_key),
            allow_insecure_tls: body.allow_insecure_tls,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/system/migrations/arr/preview",
    tag = "System",
    request_body = ArrMigrationPlanBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Read-only dry-run migration diff and compatibility warnings", body = ArrMigrationPreviewDto),
        (status = 400, description = "Invalid request or mapping", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive Admin web session with system.settings and system.users", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 502, description = "Upstream source unreachable", body = ErrorEnvelope)
    )
)]
pub(super) async fn preview_arr_migration(
    State(state): State<Arc<ServerState>>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Json(body): Json<ArrMigrationPlanBody>,
) -> Result<Json<ArrMigrationPreviewDto>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    state
        .check_ops_rate_limit("system.arr_migration", principal.user_id)
        .await?;
    let req = parse_plan_request(body)?;
    let preview = state.runtime.arr_migration.preview(req).await?;
    Ok(Json(preview.into()))
}

#[utoipa::path(
    post,
    path = "/system/migrations/arr/start",
    tag = "System",
    request_body = ArrMigrationPlanBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 202, description = "Migration job enqueued", body = ArrMigrationStartResponseDto),
        (status = 400, description = "Invalid request or mapping", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive Admin web session with system.settings and system.users", body = ErrorEnvelope),
        (status = 429, description = "Too many requests", body = ErrorEnvelope),
        (status = 502, description = "Upstream source unreachable", body = ErrorEnvelope)
    )
)]
pub(super) async fn start_arr_migration(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminWebSessionSystemSettingsAndUsers(principal): AdminWebSessionSystemSettingsAndUsers,
    Json(body): Json<ArrMigrationPlanBody>,
) -> Result<(StatusCode, Json<ArrMigrationStartResponseDto>), ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    state
        .check_ops_rate_limit("system.arr_migration", principal.user_id)
        .await?;
    let cutover = body.cutover_mode.as_str();
    let redacted_url = redact_url_secrets(&body.base_url);
    let req = parse_plan_request(body)?;
    let res = state
        .runtime
        .arr_migration
        .start_migration(req, Some(principal.user_id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "system.arr_migration_started",
            None,
            &ctx,
            json!({
                "job_id": res.job_id.as_i64(),
                "source_kind": res.source_kind.as_str(),
                "base_url": redacted_url,
                "cutover_mode": cutover,
            }),
        )
        .await;
    Ok((StatusCode::ACCEPTED, Json(res.into())))
}
