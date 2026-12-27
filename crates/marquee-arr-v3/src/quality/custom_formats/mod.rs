//! Arr v3 `/customformat` and `/customformat/schema` CRUD handlers.
//!
//! Owns HTTP extraction, pre-path/pre-body RBAC, scope resolution, and audit recording for custom
//! format endpoints. Delegates specification/field wire mapping to `custom_formats::mapping` and
//! persistence to `marquee-core::quality`.
//! Invariant: requires `ArrRequireLibraryView` for reads and `ArrRequireSystemSettings` for writes.

mod mapping;

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::AppRuntime;
use marquee_domain::CustomFormatId;

use self::mapping::{cf_to_arr_json, parse_cf_input};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrRequireLibraryView, ArrRequireSystemSettings, ArrScopeExt,
};

pub(crate) use self::mapping::indexer_flag_name_to_id;

pub async fn custom_format_schema(
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
) -> Result<Json<Value>, ArrError> {
    Ok(Json(json!([
        { "implementation": "ReleaseTitleSpecification", "implementationName": "Release Title", "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }] },
        { "implementation": "ReleaseGroupSpecification", "implementationName": "Release Group", "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }] },
        { "implementation": "EditionSpecification", "implementationName": "Edition", "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }] },
        { "implementation": "SourceSpecification", "implementationName": "Source", "fields": [{ "name": "value", "label": "Source", "type": "select" }] },
        { "implementation": "ResolutionSpecification", "implementationName": "Resolution", "fields": [{ "name": "value", "label": "Resolution", "type": "select" }] },
        { "implementation": "QualityModifierSpecification", "implementationName": "Quality Modifier", "fields": [{ "name": "value", "label": "Quality Modifier", "type": "select" }] },
        { "implementation": "LanguageSpecification", "implementationName": "Language", "fields": [{ "name": "value", "label": "Language", "type": "select" }, { "name": "exceptLanguage", "label": "Except Language", "type": "checkbox" }] },
        { "implementation": "IndexerFlagSpecification", "implementationName": "Indexer Flag", "fields": [{ "name": "value", "label": "Flag", "type": "select" }] },
        { "implementation": "SizeSpecification", "implementationName": "Size", "fields": [{ "name": "min", "type": "number" }, { "name": "max", "type": "number" }] },
        { "implementation": "ReleaseTypeSpecification", "implementationName": "Release Type", "fields": [{ "name": "value", "label": "Release Type", "type": "select" }] },
        { "implementation": "YearSpecification", "implementationName": "Year", "fields": [{ "name": "min", "type": "number" }, { "name": "max", "type": "number" }] },
        { "implementation": "AudioChannelsSpecification", "implementationName": "Audio Channels", "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }] }
    ])))
}

pub async fn list_custom_formats(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let rows = runtime.quality.list_custom_formats().await?;
    Ok(Json(Value::Array(
        rows.iter().map(|cf| cf_to_arr_json(cf, is_sonarr)).collect(),
    )))
}

pub async fn get_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let cf = runtime
        .quality
        .get_custom_format(CustomFormatId::new(id))
        .await?;
    Ok(Json(cf_to_arr_json(&cf, is_sonarr)))
}

pub async fn create_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let input = parse_cf_input(&body, is_sonarr)?;
    let created = runtime.quality.create_custom_format(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "custom_format.created",
            None,
            audit_ctx,
            Some(json!({
                "custom_format_id": created.id.as_i64(),
                "name": created.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok((StatusCode::CREATED, Json(cf_to_arr_json(&created, is_sonarr))))
}

pub async fn update_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_custom_format(CustomFormatId::new(id))
        .await?;
    let mut input = parse_cf_input(&body, is_sonarr)?;
    input.description = existing.description;
    let updated = runtime
        .quality
        .update_custom_format(CustomFormatId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "custom_format.updated",
            None,
            audit_ctx,
            Some(json!({
                "custom_format_id": updated.id.as_i64(),
                "name": updated.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(cf_to_arr_json(&updated, is_sonarr)))
}

pub async fn delete_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    runtime
        .quality
        .delete_custom_format(CustomFormatId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "custom_format.deleted",
            None,
            audit_ctx,
            Some(json!({ "custom_format_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}
