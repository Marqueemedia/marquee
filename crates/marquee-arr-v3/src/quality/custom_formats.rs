use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, CustomFormatView, SaveCustomFormatInput};
use marquee_domain::CustomFormatId;
use marquee_domain::quality::FormatCondition;

use crate::{ArrError, ArrId, ArrPrincipal};

fn arr_source_id_to_name(id: i64) -> Option<&'static str> {
    match id {
        1 => Some("cam"),
        2 => Some("telesync"),
        3 => Some("telecine"),
        4 => Some("workprint"),
        5 => Some("dvd"),
        6 => Some("tv"),
        7 => Some("webdl"),
        8 => Some("webrip"),
        9 => Some("bluray"),
        _ => None,
    }
}

fn source_name_to_arr_id(name: &str) -> Option<i64> {
    match name.trim().to_ascii_lowercase().as_str() {
        "cam" => Some(1),
        "telesync" => Some(2),
        "telecine" => Some(3),
        "workprint" => Some(4),
        "dvd" => Some(5),
        "tv" | "television" | "hdtv" => Some(6),
        "webdl" | "web-dl" | "web" => Some(7),
        "webrip" => Some(8),
        "bluray" | "blu-ray" => Some(9),
        _ => None,
    }
}

fn arr_modifier_id_to_name(id: i64) -> Option<&'static str> {
    match id {
        0 => Some("none"),
        1 => Some("regional"),
        2 => Some("screener"),
        3 => Some("rawhd"),
        4 => Some("brdisk"),
        5 => Some("remux"),
        _ => None,
    }
}

fn modifier_name_to_arr_id(name: &str) -> Option<i64> {
    match name.trim().to_ascii_lowercase().as_str() {
        "none" => Some(0),
        "regional" => Some(1),
        "screener" => Some(2),
        "rawhd" => Some(3),
        "brdisk" => Some(4),
        "remux" => Some(5),
        _ => None,
    }
}

fn arr_resolution_id_to_name(id: i64) -> Option<&'static str> {
    match id {
        360 => Some("360p"),
        480 => Some("480p"),
        576 => Some("576p"),
        720 => Some("720p"),
        1080 => Some("1080p"),
        2160 => Some("2160p"),
        _ => None,
    }
}

fn resolution_name_to_arr_id(name: &str) -> Option<i64> {
    name.trim()
        .trim_end_matches(['p', 'P'])
        .parse::<i64>()
        .ok()
        .filter(|v| matches!(v, 360 | 480 | 576 | 720 | 1080 | 2160))
}

fn extract_arr_field<'a>(spec: &'a Value, field_name: &str) -> Option<&'a Value> {
    if let Some(fields_arr) = spec.get("fields").and_then(Value::as_array) {
        fields_arr
            .iter()
            .find(|f| f.get("name").and_then(Value::as_str) == Some(field_name))
            .and_then(|f| f.get("value"))
    } else if let Some(fields_obj) = spec.get("fields").and_then(Value::as_object) {
        fields_obj.get(field_name)
    } else {
        None
    }
}

fn condition_to_arr_spec(cond: &FormatCondition) -> Value {
    let implementation = match cond.condition_type.as_str() {
        "release_title" => "ReleaseTitleSpecification",
        "release_group" => "ReleaseGroupSpecification",
        "edition" => "EditionSpecification",
        "source" => "SourceSpecification",
        "resolution" => "ResolutionSpecification",
        "quality_modifier" => "QualityModifierSpecification",
        "language" => "LanguageSpecification",
        "indexer_flag" => "IndexerFlagSpecification",
        "size" => "SizeSpecification",
        _ => "ReleaseTitleSpecification",
    };

    let fields = if cond.condition_type == "size" {
        let mut parts = cond.pattern.split("..");
        let min_val = parts
            .next()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let max_val = parts
            .next()
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(100.0);
        json!([
            { "name": "min", "value": min_val },
            { "name": "max", "value": max_val },
        ])
    } else {
        let field_val = match cond.condition_type.as_str() {
            "source" => source_name_to_arr_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "resolution" => resolution_name_to_arr_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "quality_modifier" => modifier_name_to_arr_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "language" => crate::system::LANGUAGES
                .iter()
                .find(|(_, name)| name.eq_ignore_ascii_case(cond.pattern.trim()))
                .map(|(id, _)| Value::from(*id))
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            _ => Value::String(cond.pattern.clone()),
        };
        json!([{ "name": "value", "value": field_val }])
    };

    json!({
        "name": cond.name,
        "implementation": implementation,
        "implementationName": implementation,
        "negate": cond.negate,
        "required": cond.required,
        "fields": fields,
    })
}

fn arr_spec_to_condition(spec: &Value) -> Option<FormatCondition> {
    if !spec.is_object() {
        return None;
    }
    let name = spec
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Condition")
        .to_string();
    let impl_name = spec
        .get("implementation")
        .and_then(Value::as_str)
        .unwrap_or("ReleaseTitleSpecification");
    let field = match impl_name {
        "ReleaseTitleSpecification" => "release_title",
        "ReleaseGroupSpecification" => "release_group",
        "EditionSpecification" => "edition",
        "SourceSpecification" => "source",
        "ResolutionSpecification" => "resolution",
        "QualityModifierSpecification" => "quality_modifier",
        "LanguageSpecification" => "language",
        "IndexerFlagSpecification" => "indexer_flag",
        "SizeSpecification" => "size",
        _ => "release_title",
    }
    .to_string();
    let negate = spec.get("negate").and_then(Value::as_bool).unwrap_or(false);
    let required = spec
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let pattern = if field == "size" {
        let min_v = extract_arr_field(spec, "min").map(json_value_to_pattern);
        let max_v = extract_arr_field(spec, "max").map(json_value_to_pattern);
        match (min_v, max_v) {
            (Some(mn), Some(mx)) => format!("{mn}..{mx}"),
            (Some(mn), None) => format!("{mn}.."),
            (None, Some(mx)) => format!("0..{mx}"),
            (None, None) => extract_arr_field(spec, "value")
                .map(json_value_to_pattern)
                .unwrap_or_default(),
        }
    } else {
        let raw_val = extract_arr_field(spec, "value").or_else(|| {
            spec.get("fields")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|f| f.get("value"))
        });
        let raw_num = raw_val.and_then(Value::as_i64).or_else(|| {
            raw_val
                .and_then(Value::as_str)
                .and_then(|s| s.trim().parse::<i64>().ok())
        });
        match (field.as_str(), raw_num) {
            ("source", Some(id)) => arr_source_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("resolution", Some(id)) => arr_resolution_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("quality_modifier", Some(id)) => arr_modifier_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("language", Some(id)) => i32::try_from(id)
                .ok()
                .and_then(|id32| {
                    crate::system::LANGUAGES
                        .iter()
                        .find(|(lid, _)| *lid == id32)
                        .map(|(_, lname)| (*lname).to_string())
                })
                .unwrap_or_else(|| id.to_string()),
            _ => raw_val.map(json_value_to_pattern).unwrap_or_default(),
        }
    };

    Some(FormatCondition {
        name,
        condition_type: field,
        pattern,
        negate,
        required,
    })
}

fn json_value_to_pattern(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

fn cf_to_arr_json(cf: &CustomFormatView) -> Value {
    let specs: Vec<Value> = cf.conditions.iter().map(condition_to_arr_spec).collect();
    json!({
        "id": cf.id.as_i64(),
        "name": cf.name,
        "includeCustomFormatWhenRenaming": cf.include_when_renaming,
        "specifications": specs,
    })
}

fn parse_cf_input(body: &Value) -> Result<SaveCustomFormatInput, ArrError> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Custom format 'name' is required"))?
        .to_string();
    let include_when_renaming = body
        .get("includeCustomFormatWhenRenaming")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let conditions: Vec<FormatCondition> = body
        .get("specifications")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(arr_spec_to_condition).collect())
        .unwrap_or_default();
    Ok(SaveCustomFormatInput {
        name,
        description: None,
        include_when_renaming,
        conditions,
    })
}

pub async fn custom_format_schema(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    Ok(Json(json!([
        {
            "implementation": "ReleaseTitleSpecification",
            "implementationName": "Release Title",
            "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }]
        },
        {
            "implementation": "ReleaseGroupSpecification",
            "implementationName": "Release Group",
            "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }]
        },
        {
            "implementation": "EditionSpecification",
            "implementationName": "Edition",
            "fields": [{ "name": "value", "label": "Regular Expression", "type": "textbox" }]
        },
        {
            "implementation": "SourceSpecification",
            "implementationName": "Source",
            "fields": [{ "name": "value", "label": "Source", "type": "select" }]
        },
        {
            "implementation": "ResolutionSpecification",
            "implementationName": "Resolution",
            "fields": [{ "name": "value", "label": "Resolution", "type": "select" }]
        },
        {
            "implementation": "QualityModifierSpecification",
            "implementationName": "Quality Modifier",
            "fields": [{ "name": "value", "label": "Quality Modifier", "type": "select" }]
        },
        {
            "implementation": "LanguageSpecification",
            "implementationName": "Language",
            "fields": [{ "name": "value", "label": "Language", "type": "select" }]
        },
        {
            "implementation": "IndexerFlagSpecification",
            "implementationName": "Indexer Flag",
            "fields": [{ "name": "value", "label": "Flag", "type": "select" }]
        },
        {
            "implementation": "SizeSpecification",
            "implementationName": "Size",
            "fields": [{ "name": "min", "type": "number" }, { "name": "max", "type": "number" }]
        }
    ])))
}

pub async fn list_custom_formats(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let rows = runtime.quality.list_custom_formats().await?;
    Ok(Json(Value::Array(
        rows.iter().map(cf_to_arr_json).collect(),
    )))
}

pub async fn get_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let cf = runtime
        .quality
        .get_custom_format(CustomFormatId::new(id))
        .await?;
    Ok(Json(cf_to_arr_json(&cf)))
}

pub async fn create_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_cf_input(&body)?;
    let created = runtime.quality.create_custom_format(input).await?;
    Ok((StatusCode::CREATED, Json(cf_to_arr_json(&created))))
}

pub async fn update_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let input = parse_cf_input(&body)?;
    let updated = runtime
        .quality
        .update_custom_format(CustomFormatId::new(id), input)
        .await?;
    Ok(Json(cf_to_arr_json(&updated)))
}

pub async fn delete_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("system.settings")?;
    runtime
        .quality
        .delete_custom_format(CustomFormatId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_object_specs_are_ignored() {
        assert!(arr_spec_to_condition(&json!(null)).is_none());
        assert!(arr_spec_to_condition(&json!(42)).is_none());
        assert!(arr_spec_to_condition(&json!("bad")).is_none());
    }
}
