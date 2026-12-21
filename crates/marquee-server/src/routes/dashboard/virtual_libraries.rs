//! Virtual library CRUD HTTP handlers (delegating to `LibraryService`) and DTOs.

use super::*;
use crate::middleware::{RequireLibraryManage};

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct VirtualLibraryRulesDto {
    #[serde(default)]
    pub library_ids: Vec<LibraryId>,
    #[serde(default)]
    pub tag_ids: Vec<TagId>,
    #[serde(default)]
    pub genre_ids: Vec<GenreId>,
    #[serde(default)]
    pub quality_profile_ids: Vec<QualityProfileId>,
    #[serde(default)]
    pub monitored: Option<bool>,
    #[serde(default)]
    pub has_file: Option<bool>,
    #[serde(default)]
    pub cutoff_met: Option<bool>,
    #[serde(default)]
    pub resolutions: Vec<String>,
    #[serde(default)]
    pub hdr_formats: Vec<String>,
    #[serde(default)]
    pub content_ratings: Vec<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub year_min: Option<i32>,
    #[serde(default)]
    pub year_max: Option<i32>,
    #[serde(default)]
    pub search: Option<String>,
}

impl From<VirtualLibraryRules> for VirtualLibraryRulesDto {
    fn from(r: VirtualLibraryRules) -> Self {
        Self {
            library_ids: r.library_ids,
            tag_ids: r.tag_ids,
            genre_ids: r.genre_ids,
            quality_profile_ids: r.quality_profile_ids,
            monitored: r.monitored,
            has_file: r.has_file,
            cutoff_met: r.cutoff_met,
            resolutions: r.resolutions,
            hdr_formats: r.hdr_formats,
            content_ratings: r.content_ratings,
            status: r.status,
            year_min: r.year_min,
            year_max: r.year_max,
            search: r.search,
        }
    }
}

impl From<VirtualLibraryRulesDto> for VirtualLibraryRules {
    fn from(r: VirtualLibraryRulesDto) -> Self {
        Self {
            library_ids: r.library_ids,
            tag_ids: r.tag_ids,
            genre_ids: r.genre_ids,
            quality_profile_ids: r.quality_profile_ids,
            monitored: r.monitored,
            has_file: r.has_file,
            cutoff_met: r.cutoff_met,
            resolutions: r.resolutions,
            hdr_formats: r.hdr_formats,
            content_ratings: r.content_ratings,
            status: r.status,
            year_min: r.year_min,
            year_max: r.year_max,
            search: r.search,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct VirtualLibraryResponse {
    pub id: VirtualLibraryId,
    pub name: String,
    pub media_type: VirtualMediaType,
    pub rules: VirtualLibraryRulesDto,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<VirtualLibraryView> for VirtualLibraryResponse {
    fn from(v: VirtualLibraryView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            media_type: v.media_type,
            rules: v.rules.into(),
            enabled: v.enabled,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

fn default_virtual_media_type() -> VirtualMediaType {
    VirtualMediaType::Any
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveVirtualLibraryBody {
    pub name: String,
    #[serde(default = "default_virtual_media_type")]
    pub media_type: VirtualMediaType,
    #[serde(default)]
    pub rules: VirtualLibraryRulesDto,
    #[serde(default = "default_true")]
    pub enabled: bool,
}


fn validate_virtual_library_body(body: &SaveVirtualLibraryBody) -> Result<(), ApiError> {
    if body.name.chars().any(char::is_control) || body.name.chars().count() > 128 {
        return Err(ApiError::validation(
            "name",
            "name must be at most 128 characters and contain no control characters",
        ));
    }
    for (field, len) in [
        ("rules.library_ids", body.rules.library_ids.len()),
        ("rules.tag_ids", body.rules.tag_ids.len()),
        ("rules.genre_ids", body.rules.genre_ids.len()),
        ("rules.quality_profile_ids", body.rules.quality_profile_ids.len()),
        ("rules.resolutions", body.rules.resolutions.len()),
        ("rules.hdr_formats", body.rules.hdr_formats.len()),
        ("rules.content_ratings", body.rules.content_ratings.len()),
    ] {
        if len > MAX_VL_LIST {
            return Err(ApiError::validation(
                field,
                format!("{field} must contain at most {MAX_VL_LIST} entries"),
            ));
        }
    }
    validate_opt_filter_text("rules.status", body.rules.status.as_deref())?;
    validate_opt_filter_text("rules.search", body.rules.search.as_deref())?;
    Ok(())
}


#[utoipa::path(
    get,
    path = "/libraries/virtual",
    tag = "Libraries",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List virtual libraries", body = [VirtualLibraryResponse])
    )
)]
pub(super) async fn list_virtual_libraries(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Vec<VirtualLibraryResponse>>, ApiError> {
    principal.require_permission("library.view")?;
    let rows = state.runtime.libraries.list_virtual_libraries().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/libraries/virtual",
    tag = "Libraries",
    request_body = SaveVirtualLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Virtual library created", body = VirtualLibraryResponse),
        (status = 409, description = "Conflict", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_virtual_library(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Json(body): Json<SaveVirtualLibraryBody>,
) -> Result<(StatusCode, Json<VirtualLibraryResponse>), ApiError> {
    principal.require_permission("library.manage")?;
    validate_virtual_library_body(&body)?;
    let saved = state
        .runtime
        .libraries
        .create_virtual_library(SaveVirtualLibraryInput {
            name: body.name,
            media_type: body.media_type,
            rules: body.rules.into(),
            enabled: body.enabled,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(saved.into())))
}

#[utoipa::path(
    get,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Virtual library details", body = VirtualLibraryResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
    principal.require_permission("library.view")?;
    let vl = state
        .runtime
        .libraries
        .get_virtual_library(VirtualLibraryId::new(id))
        .await?;
    Ok(Json(vl.into()))
}

#[utoipa::path(
    patch,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    request_body = SaveVirtualLibraryBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Virtual library updated", body = VirtualLibraryResponse),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_virtual_library(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    Json(body): Json<SaveVirtualLibraryBody>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
    principal.require_permission("library.manage")?;
    validate_virtual_library_body(&body)?;
    let updated = state
        .runtime
        .libraries
        .update_virtual_library(
            VirtualLibraryId::new(id),
            SaveVirtualLibraryInput {
                name: body.name,
                media_type: body.media_type,
                rules: body.rules.into(),
                enabled: body.enabled,
            },
        )
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/libraries/virtual/{id}",
    tag = "Libraries",
    params(("id" = VirtualLibraryId, Path, description = "Virtual library ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Virtual library deleted"),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_virtual_library(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("library.manage")?;
    state
        .runtime
        .libraries
        .delete_virtual_library(VirtualLibraryId::new(id))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

