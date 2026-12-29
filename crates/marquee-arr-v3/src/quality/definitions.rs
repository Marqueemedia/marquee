//! Arr v3 `/qualitydefinition` and `/qualitydefinition/update` size-limit compatibility handlers.
//!
//! Owns projecting `QualityDefinitionView` MB/min bounds into Radarr/Sonarr quality definition DTOs
//! and validating single/bulk updates via `QualityService`. Does *not* own quality profiles
//! (`quality/profiles.rs`) or size-check scoring (`marquee-domain::quality`).
//! Invariants: rejects non-numeric/non-finite/out-of-range floats, enforces `ArrScope` isolation on
//! reads and writes, performs bulk updates atomically, and requires pre-body `system.settings` on writes.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{Json, extract::State};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, QualityDefinitionView, UpdateQualityDefinitionInput};
use marquee_domain::QualityDefinitionId;

use super::{canonical_quality_id, quality_object_json};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrRequireLibraryView, ArrRequireSystemSettings, ArrScope,
    ArrScopeExt, scope_is_sonarr,
};

const MAX_BULK_QUALITY_DEFINITIONS: usize = 200;
const MAX_MB_PER_MIN: f64 = 10_000.0;

fn parse_required_size(v: Option<&Value>, field: &str) -> Result<f64, ArrError> {
    match v {
        None | Some(Value::Null) => Ok(0.0),
        Some(raw) => {
            let n = raw.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                ArrError::bad_request(format!("'{field}' must be a finite number"))
            })?;
            if !(0.0..=MAX_MB_PER_MIN).contains(&n) {
                return Err(ArrError::bad_request(format!(
                    "'{field}' must be between 0 and {MAX_MB_PER_MIN}"
                )));
            }
            Ok(n)
        }
    }
}

fn parse_optional_size(v: Option<&Value>, field: &str) -> Result<Option<f64>, ArrError> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => {
            let n = raw.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                ArrError::bad_request(format!("'{field}' must be a finite number or null"))
            })?;
            if !(0.0..=MAX_MB_PER_MIN).contains(&n) {
                return Err(ArrError::bad_request(format!(
                    "'{field}' must be between 0 and {MAX_MB_PER_MIN}"
                )));
            }
            Ok(Some(n))
        }
    }
}

fn parse_definition_input(item: &Value) -> Result<UpdateQualityDefinitionInput, ArrError> {
    if !item.is_object() {
        return Err(ArrError::bad_request(
            "Quality definition entry must be a JSON object",
        ));
    }
    Ok(UpdateQualityDefinitionInput {
        title: item.get("title").and_then(Value::as_str).map(str::to_string),
        min_mb_per_min: parse_required_size(item.get("minSize"), "minSize")?,
        max_mb_per_min: parse_optional_size(item.get("maxSize"), "maxSize")?,
        preferred_mb_per_min: parse_optional_size(item.get("preferredSize"), "preferredSize")?,
    })
}

fn scope_definition_filter(
    is_sonarr: bool,
    scope: ArrScope,
) -> Option<&'static str> {
    if scope == ArrScope::Unified {
        None
    } else if is_sonarr {
        Some("series")
    } else {
        Some("movie")
    }
}

fn def_visible_in_scope(def_media_type: &str, scope_filter: Option<&str>) -> bool {
    scope_filter.is_none_or(|mt| def_media_type.eq_ignore_ascii_case(mt))
}

fn qdef_to_arr_json(d: &QualityDefinitionView) -> Value {
    json!({
        "id": d.id.as_i64(),
        "quality": quality_object_json(&d.quality_name),
        "title": d.title,
        "weight": canonical_quality_id(&d.quality_name),
        "minSize": d.min_mb_per_min,
        "maxSize": d.max_mb_per_min,
        "preferredSize": d.preferred_mb_per_min,
    })
}

pub async fn list_quality_definitions(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrScopeExt(scope): ArrScopeExt,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let filter = scope_definition_filter(is_sonarr, scope);
    let defs = runtime
        .quality
        .list_quality_definitions_filtered(filter)
        .await?;
    Ok(Json(Value::Array(
        defs.iter().map(qdef_to_arr_json).collect(),
    )))
}

pub async fn get_quality_definition(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let filter = scope_definition_filter(is_sonarr, scope);
    let defs = runtime
        .quality
        .list_quality_definitions_filtered(filter)
        .await?;
    let def = defs
        .into_iter()
        .find(|d| d.id.as_i64() == id)
        .ok_or_else(|| ArrError::not_found(format!("Quality definition {id} not found")))?;
    Ok(Json(qdef_to_arr_json(&def)))
}

pub async fn update_quality_definition(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let filter = scope_definition_filter(is_sonarr, scope);
    let existing = runtime.quality.list_quality_definitions().await?;
    let matches_scope = existing
        .iter()
        .any(|d| d.id.as_i64() == id && def_visible_in_scope(&d.media_type, filter));
    if !matches_scope {
        return Err(ArrError::not_found(format!(
            "Quality definition {id} not found"
        )));
    }
    let input = parse_definition_input(&body)?;
    let updated = runtime
        .quality
        .update_quality_definition(QualityDefinitionId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "quality_definition.updated",
            None,
            audit_ctx,
            Some(json!({
                "quality_definition_id": updated.id.as_i64(),
                "quality_name": updated.quality_name,
                "media_type": updated.media_type,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(qdef_to_arr_json(&updated)))
}

pub async fn bulk_update_quality_definitions(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    Json(items): Json<Vec<Value>>,
) -> Result<Json<Value>, ArrError> {
    if items.len() > MAX_BULK_QUALITY_DEFINITIONS {
        return Err(ArrError::bad_request(format!(
            "Quality definition bulk update cannot exceed {MAX_BULK_QUALITY_DEFINITIONS} entries"
        )));
    }
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let filter = scope_definition_filter(is_sonarr, scope);
    let all_defs: HashMap<i64, String> = runtime
        .quality
        .list_quality_definitions()
        .await?
        .into_iter()
        .map(|d| (d.id.as_i64(), d.media_type))
        .collect();

    let mut updates = Vec::with_capacity(items.len());
    for item in &items {
        if !item.is_object() {
            return Err(ArrError::bad_request(
                "Quality definition entry must be a JSON object",
            ));
        }
        let id = item
            .get("id")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
            .ok_or_else(|| {
                ArrError::bad_request("Each quality definition entry requires a positive integer 'id'")
            })?;
        match all_defs.get(&id) {
            Some(mt) if def_visible_in_scope(mt, filter) => {}
            _ => {
                return Err(ArrError::not_found(format!(
                    "Quality definition {id} not found"
                )));
            }
        }
        let input = parse_definition_input(item)?;
        updates.push((QualityDefinitionId::new(id), input));
    }

    let updated = runtime
        .quality
        .bulk_update_quality_definitions(updates)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "quality_definition.bulk_updated",
            None,
            audit_ctx,
            Some(json!({
                "count": updated.len(),
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(Value::Array(
        updated.iter().map(qdef_to_arr_json).collect(),
    )))
}
