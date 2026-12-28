//! Routing settings and rule CRUD/reorder HTTP handlers (`/routing/settings`, `/routing/rules*`).
//!
//! Owns DTOs, condition validation, and handlers delegating to `marquee-core::routing`.
//! Does *not* own simulation or reconciliation (`routing::reconcile`).
//! Invariants: reads accept `RequireLibraryManageOrSystemSettings`; mutations enforce
//! `RequireSystemSettings` before `Path`/`JsonObject` extraction, rate-limit, and emit `audit_logs`.

use std::sync::Arc;

use axum::{Extension, Json, extract::{Path, State}, http::StatusCode};
use chrono::{DateTime, Utc};
use marquee_core::{
    CreateRoutingRuleInput, RoutingRuleView, UpdateRoutingRuleInput, VersionsSettings,
};
use marquee_domain::{
    ImportConflictPolicy, LibraryId, MediaType, RootFolderId, RoutingConditions, RoutingRuleId,
    VersionFolderLayout,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::{
    MAX_ELEMENT_CHARS, MAX_REORDER_RULES, MAX_ROUTING_VEC, default_true, deserialize_double_option,
    validate_opt_bounded_text,
};
use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryManageOrSystemSettings, RequireSystemSettings, ServerState,
};
use crate::proxy::RequestContext;

fn default_conflict_policy() -> ImportConflictPolicy {
    ImportConflictPolicy::WarnKeepCurrent
}

fn validate_routing_str_list(field: &str, items: &[String]) -> Result<(), ApiError> {
    if items.len() > MAX_ROUTING_VEC {
        return Err(ApiError::validation(
            field,
            format!("{field} must contain at most {MAX_ROUTING_VEC} entries"),
        ));
    }
    for item in items {
        if item.chars().any(char::is_control) || item.trim().chars().count() > MAX_ELEMENT_CHARS {
            return Err(ApiError::validation(
                field,
                format!(
                    "{field} entries must be at most {MAX_ELEMENT_CHARS} characters and contain no control characters"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_routing_conditions(c: &RoutingConditions) -> Result<(), ApiError> {
    for (field, len) in [
        ("conditions.tag_ids", c.tag_ids.len()),
        ("conditions.genre_ids", c.genre_ids.len()),
        ("conditions.quality_profile_ids", c.quality_profile_ids.len()),
    ] {
        if len > MAX_ROUTING_VEC {
            return Err(ApiError::validation(
                field,
                format!("{field} must contain at most {MAX_ROUTING_VEC} entries"),
            ));
        }
    }
    validate_routing_str_list("conditions.resolutions", &c.resolutions)?;
    validate_routing_str_list("conditions.hdr_formats", &c.hdr_formats)?;
    validate_routing_str_list("conditions.content_ratings", &c.content_ratings)?;
    validate_routing_str_list("conditions.original_languages", &c.original_languages)?;
    validate_opt_bounded_text("conditions.edition_regex", c.edition_regex.as_deref(), 256)?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VersionsSettingsResponse {
    pub folder_layout: VersionFolderLayout,
    pub default_label_from_library: bool,
}

impl From<VersionsSettings> for VersionsSettingsResponse {
    fn from(v: VersionsSettings) -> Self {
        Self {
            folder_layout: v.folder_layout,
            default_label_from_library: v.default_label_from_library,
        }
    }
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct UpdateVersionsSettingsBody {
    pub folder_layout: VersionFolderLayout,
    #[serde(default = "default_true")]
    pub default_label_from_library: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RoutingRuleResponse {
    pub id: RoutingRuleId,
    pub name: String,
    pub priority: i32,
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_library_name: String,
    pub target_root_folder_id: RootFolderId,
    pub target_root_folder_path: String,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    pub relocate_on_import: bool,
    pub auto_move_on_retag: bool,
    pub import_conflict_policy: ImportConflictPolicy,
    pub apply_to_unified_arr: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RoutingRuleView> for RoutingRuleResponse {
    fn from(v: RoutingRuleView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            priority: v.priority,
            enabled: v.enabled,
            media_type: v.media_type,
            target_library_id: v.target_library_id,
            target_library_name: v.target_library_name,
            target_root_folder_id: v.target_root_folder_id,
            target_root_folder_path: v.target_root_folder_path,
            default_label: v.default_label,
            conditions: v.conditions,
            relocate_on_import: v.relocate_on_import,
            auto_move_on_retag: v.auto_move_on_retag,
            import_conflict_policy: v.import_conflict_policy,
            apply_to_unified_arr: v.apply_to_unified_arr,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateRoutingRuleBody {
    pub name: String,
    pub priority: Option<i32>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub media_type: MediaType,
    pub target_library_id: LibraryId,
    pub target_root_folder_id: RootFolderId,
    pub default_label: Option<String>,
    pub conditions: RoutingConditions,
    #[serde(default)]
    pub relocate_on_import: bool,
    #[serde(default)]
    pub auto_move_on_retag: bool,
    #[serde(default = "default_conflict_policy")]
    pub import_conflict_policy: ImportConflictPolicy,
    #[serde(default)]
    pub apply_to_unified_arr: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateRoutingRuleBody {
    pub name: Option<String>,
    pub priority: Option<i32>,
    pub enabled: Option<bool>,
    pub media_type: Option<MediaType>,
    pub target_library_id: Option<LibraryId>,
    pub target_root_folder_id: Option<RootFolderId>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    #[schema(value_type = Option<String>)]
    pub default_label: Option<Option<String>>,
    pub conditions: Option<RoutingConditions>,
    pub relocate_on_import: Option<bool>,
    pub auto_move_on_retag: Option<bool>,
    pub import_conflict_policy: Option<ImportConflictPolicy>,
    pub apply_to_unified_arr: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ReorderRoutingRulesBody {
    pub rule_ids: Vec<RoutingRuleId>,
}

#[utoipa::path(
    get,
    path = "/routing/settings",
    tag = "Routing",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Versions & Multi-Library preferences", body = VersionsSettingsResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_routing_settings(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManageOrSystemSettings(_principal): RequireLibraryManageOrSystemSettings,
) -> Result<Json<VersionsSettingsResponse>, ApiError> {
    let settings = state.runtime.routing.get_settings().await?;
    Ok(Json(settings.into()))
}

#[utoipa::path(
    put,
    path = "/routing/settings",
    tag = "Routing",
    request_body = UpdateVersionsSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Updated Versions & Multi-Library preferences", body = VersionsSettingsResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_routing_settings(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateVersionsSettingsBody>,
) -> Result<Json<VersionsSettingsResponse>, ApiError> {
    state
        .check_interactive_rate_limit("routing.settings_update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .routing
        .update_settings(VersionsSettings {
            folder_layout: body.folder_layout,
            default_label_from_library: body.default_label_from_library,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.settings_updated",
            None,
            &ctx,
            json!({
                "folder_layout": updated.folder_layout,
                "default_label_from_library": updated.default_label_from_library,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/routing/rules",
    tag = "Routing",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Ordered list of library routing rules", body = [RoutingRuleResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_routing_rules(
    State(state): State<Arc<ServerState>>,
    RequireLibraryManageOrSystemSettings(_principal): RequireLibraryManageOrSystemSettings,
) -> Result<Json<Vec<RoutingRuleResponse>>, ApiError> {
    let rules = state.runtime.routing.list_rules().await?;
    Ok(Json(rules.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/routing/rules",
    tag = "Routing",
    request_body = CreateRoutingRuleBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 201, description = "Routing rule created", body = RoutingRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Referenced library or root folder not found", body = ErrorEnvelope),
        (status = 409, description = "Duplicate rule name", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<CreateRoutingRuleBody>,
) -> Result<(StatusCode, Json<RoutingRuleResponse>), ApiError> {
    state
        .check_interactive_rate_limit("routing.rules_create", principal.user_id)
        .await?;
    validate_routing_conditions(&body.conditions)?;
    let rule = state
        .runtime
        .routing
        .create_rule(CreateRoutingRuleInput {
            name: body.name,
            priority: body.priority,
            enabled: body.enabled,
            media_type: body.media_type,
            target_library_id: body.target_library_id,
            target_root_folder_id: body.target_root_folder_id,
            default_label: body.default_label,
            conditions: body.conditions,
            relocate_on_import: body.relocate_on_import,
            auto_move_on_retag: body.auto_move_on_retag,
            import_conflict_policy: body.import_conflict_policy,
            apply_to_unified_arr: body.apply_to_unified_arr,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_created",
            None,
            &ctx,
            json!({ "rule_id": rule.id.as_i64(), "name": rule.name }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(rule.into())))
}

#[utoipa::path(
    patch,
    path = "/routing/rules/{id}",
    tag = "Routing",
    params(("id" = RoutingRuleId, Path, description = "Routing rule ID")),
    request_body = UpdateRoutingRuleBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Routing rule updated", body = RoutingRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Conflict", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<UpdateRoutingRuleBody>,
) -> Result<Json<RoutingRuleResponse>, ApiError> {
    state
        .check_interactive_rate_limit("routing.rules_update", principal.user_id)
        .await?;
    if let Some(ref cond) = body.conditions {
        validate_routing_conditions(cond)?;
    }
    let rule = state
        .runtime
        .routing
        .update_rule(
            RoutingRuleId::new(id),
            UpdateRoutingRuleInput {
                name: body.name,
                priority: body.priority,
                enabled: body.enabled,
                media_type: body.media_type,
                target_library_id: body.target_library_id,
                target_root_folder_id: body.target_root_folder_id,
                default_label: body.default_label,
                conditions: body.conditions,
                relocate_on_import: body.relocate_on_import,
                auto_move_on_retag: body.auto_move_on_retag,
                import_conflict_policy: body.import_conflict_policy,
                apply_to_unified_arr: body.apply_to_unified_arr,
            },
        )
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_updated",
            None,
            &ctx,
            json!({ "rule_id": rule.id.as_i64(), "name": rule.name, "enabled": rule.enabled }),
        )
        .await;
    Ok(Json(rule.into()))
}

#[utoipa::path(
    delete,
    path = "/routing/rules/{id}",
    tag = "Routing",
    params(("id" = RoutingRuleId, Path, description = "Routing rule ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 204, description = "Routing rule deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn delete_routing_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("routing.rules_delete", principal.user_id)
        .await?;
    state
        .runtime
        .routing
        .delete_rule(RoutingRuleId::new(id))
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rule_deleted",
            None,
            &ctx,
            json!({ "rule_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/routing/rules/reorder",
    tag = "Routing",
    request_body = ReorderRoutingRulesBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Reordered routing rules", body = [RoutingRuleResponse]),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Unknown routing rule ID", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn reorder_routing_rules(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<ReorderRoutingRulesBody>,
) -> Result<Json<Vec<RoutingRuleResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("routing.rules_reorder", principal.user_id)
        .await?;
    if body.rule_ids.is_empty() {
        return Err(ApiError::validation(
            "rule_ids",
            "rule_ids must contain at least one routing rule ID",
        ));
    }
    if body.rule_ids.len() > MAX_REORDER_RULES {
        return Err(ApiError::validation(
            "rule_ids",
            format!("rule_ids must contain at most {MAX_REORDER_RULES} entries"),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for rid in &body.rule_ids {
        if rid.as_i64() <= 0 {
            return Err(ApiError::validation(
                "rule_ids",
                "rule_ids must contain only positive integers",
            ));
        }
        if !seen.insert(rid.as_i64()) {
            return Err(ApiError::validation(
                "rule_ids",
                format!("Duplicate routing rule ID {} in rule_ids", rid.as_i64()),
            ));
        }
    }
    let count = body.rule_ids.len();
    let rules = state.runtime.routing.reorder_rules(body.rule_ids).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "routing.rules_reordered",
            None,
            &ctx,
            json!({ "count": count }),
        )
        .await;
    Ok(Json(rules.into_iter().map(Into::into).collect()))
}
