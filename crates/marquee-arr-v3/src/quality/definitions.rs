//! Arr v3 `/qualitydefinition` and `/qualitydefinition/update` size-limit compatibility handlers.
//!
//! Owns projecting `QualityDefinitionView` MB/min bounds into Radarr/Sonarr quality definition DTOs
//! and validating single/bulk updates via `QualityService`. Does *not* own quality profiles
//! (`quality/profiles.rs`) or size-check scoring (`marquee-domain::quality`).
//! Invariant: rejects non-finite floats, caps bulk updates at `MAX_BULK_QUALITY_DEFINITIONS` (200), and requires `system.settings` on writes.

use std::sync::Arc;

use axum::{Json, extract::State};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, QualityDefinitionView, UpdateQualityDefinitionInput};
use marquee_domain::QualityDefinitionId;

use super::{canonical_quality_id, quality_object_json};
use crate::{ArrError, ArrId, ArrPrincipal, ArrScopeExt, scope_is_sonarr};

const MAX_BULK_QUALITY_DEFINITIONS: usize = 200;

fn finite_f64(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite())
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
    ArrPrincipal(principal): ArrPrincipal,
    ArrScopeExt(scope): ArrScopeExt,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let is_sonarr = scope_is_sonarr(&runtime, scope).await?;
    let media_type = if is_sonarr { "series" } else { "movie" };
    let defs = runtime
        .quality
        .list_quality_definitions_filtered(Some(media_type))
        .await?;
    Ok(Json(Value::Array(
        defs.iter().map(qdef_to_arr_json).collect(),
    )))
}

pub async fn get_quality_definition(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let defs = runtime.quality.list_quality_definitions().await?;
    let def = defs
        .into_iter()
        .find(|d| d.id.as_i64() == id)
        .ok_or_else(|| ArrError::not_found(format!("Quality definition {id} not found")))?;
    Ok(Json(qdef_to_arr_json(&def)))
}

pub async fn update_quality_definition(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let updated = runtime
        .quality
        .update_quality_definition(
            QualityDefinitionId::new(id),
            UpdateQualityDefinitionInput {
                title: body.get("title").and_then(Value::as_str).map(str::to_string),
                min_mb_per_min: finite_f64(body.get("minSize")).unwrap_or(0.0),
                max_mb_per_min: finite_f64(body.get("maxSize")),
                preferred_mb_per_min: finite_f64(body.get("preferredSize")),
            },
        )
        .await?;
    Ok(Json(qdef_to_arr_json(&updated)))
}

pub async fn bulk_update_quality_definitions(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(items): Json<Vec<Value>>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    if items.len() > MAX_BULK_QUALITY_DEFINITIONS {
        return Err(ArrError::bad_request(format!(
            "Quality definition bulk update cannot exceed {MAX_BULK_QUALITY_DEFINITIONS} entries"
        )));
    }
    let mut updated = Vec::new();
    for item in items {
        if let Some(id) = item.get("id").and_then(Value::as_i64).filter(|v| *v > 0) {
            let row = runtime
                .quality
                .update_quality_definition(
                    QualityDefinitionId::new(id),
                    UpdateQualityDefinitionInput {
                        title: item.get("title").and_then(Value::as_str).map(str::to_string),
                        min_mb_per_min: finite_f64(item.get("minSize")).unwrap_or(0.0),
                        max_mb_per_min: finite_f64(item.get("maxSize")),
                        preferred_mb_per_min: finite_f64(item.get("preferredSize")),
                    },
                )
                .await?;
            updated.push(qdef_to_arr_json(&row));
        }
    }
    Ok(Json(Value::Array(updated)))
}
