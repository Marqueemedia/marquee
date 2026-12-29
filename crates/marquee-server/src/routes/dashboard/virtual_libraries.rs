//! Virtual library CRUD HTTP endpoints (`/libraries/virtual/*`) and DTOs.
//!
//! Delegates persistence to `marquee-core::libraries`. Does *not* own rule evaluation during
//! browse (`dashboard::browse` / `marquee-core::read_models`).
//! Invariants: reads require `library.view`; mutations require `library.manage` before `Path`/JSON
//! extraction, reject non-object JSON arrays, rate-limit, and emit `audit_logs`.

use super::*;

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


const MAX_VL_ELEMENT_LEN: usize = 64;

fn validate_vl_str_list(field: &str, items: &[String]) -> Result<(), ApiError> {
    if items.len() > MAX_VL_LIST {
        return Err(ApiError::validation(
            field,
            format!("{field} must contain at most {MAX_VL_LIST} entries"),
        ));
    }
    for item in items {
        if item.chars().any(char::is_control) || item.trim().chars().count() > MAX_VL_ELEMENT_LEN {
            return Err(ApiError::validation(
                field,
                format!(
                    "{field} entries must be at most {MAX_VL_ELEMENT_LEN} characters and contain no control characters"
                ),
            ));
        }
    }
    Ok(())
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
    ] {
        if len > MAX_VL_LIST {
            return Err(ApiError::validation(
                field,
                format!("{field} must contain at most {MAX_VL_LIST} entries"),
            ));
        }
    }
    validate_vl_str_list("rules.resolutions", &body.rules.resolutions)?;
    validate_vl_str_list("rules.hdr_formats", &body.rules.hdr_formats)?;
    validate_vl_str_list("rules.content_ratings", &body.rules.content_ratings)?;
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
        (status = 200, description = "List virtual libraries", body = [VirtualLibraryResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_virtual_libraries(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
) -> Result<Json<Vec<VirtualLibraryResponse>>, ApiError> {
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
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_virtual_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    JsonObject(body): JsonObject<SaveVirtualLibraryBody>,
) -> Result<(StatusCode, Json<VirtualLibraryResponse>), ApiError> {
    state
        .check_interactive_rate_limit("virtual_libraries.create", principal.user_id)
        .await?;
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
    state
        .record_audit(
            Some(principal.user_id),
            "virtual_library.created",
            None,
            &ctx,
            serde_json::json!({
                "virtual_library_id": saved.id.as_i64(),
                "name": saved.name,
                "media_type": saved.media_type,
            }),
        )
        .await;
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
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_virtual_library(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(_principal): RequireLibraryView,
    Path(id): Path<i64>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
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
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_virtual_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveVirtualLibraryBody>,
) -> Result<Json<VirtualLibraryResponse>, ApiError> {
    state
        .check_interactive_rate_limit("virtual_libraries.update", principal.user_id)
        .await?;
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
    state
        .record_audit(
            Some(principal.user_id),
            "virtual_library.updated",
            None,
            &ctx,
            serde_json::json!({
                "virtual_library_id": updated.id.as_i64(),
                "name": updated.name,
                "enabled": updated.enabled,
            }),
        )
        .await;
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
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_virtual_library(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireLibraryManage(principal): RequireLibraryManage,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("virtual_libraries.delete", principal.user_id)
        .await?;
    state
        .runtime
        .libraries
        .delete_virtual_library(VirtualLibraryId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "virtual_library.deleted",
            None,
            &ctx,
            serde_json::json!({ "virtual_library_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

