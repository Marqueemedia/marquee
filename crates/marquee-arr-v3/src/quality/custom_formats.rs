//! Arr v3 `/customformat` and `/customformat/schema` CRUD and specification translation handlers.
//!
//! Owns bidirectional translation between Radarr/Sonarr v3 custom-format specifications/fields
//! (including Radarr vs. Sonarr source IDs and indexer flags) and Marquee `FormatCondition` models.
//! Does *not* own custom-format evaluation or storage (`marquee-domain::quality`, `marquee-core::quality`).
//! Invariant: enforces `library.view` for reads and `system.settings` for mutations; zero SeaORM access.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::{AppRuntime, CustomFormatView, SaveCustomFormatInput};
use marquee_domain::CustomFormatId;
use marquee_domain::quality::FormatCondition;

use crate::{ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrRequireSystemSettings, ArrScopeExt};

fn arr_release_type_id_to_name(id: i64) -> Option<&'static str> {
    match id {
        1 => Some("single_episode"),
        2 => Some("multi_episode"),
        3 => Some("season_pack"),
        _ => None,
    }
}

fn release_type_name_to_arr_id(name: &str) -> Option<i64> {
    match name
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '_'], "")
        .as_str()
    {
        "singleepisode" | "1" => Some(1),
        "multiepisode" | "2" => Some(2),
        "seasonpack" | "3" => Some(3),
        _ => None,
    }
}

fn arr_source_id_to_name(id: i64, is_sonarr: bool) -> Option<&'static str> {
    if is_sonarr {
        match id {
            1 => Some("television"),
            2 => Some("televisionRaw"),
            3 => Some("web"),
            4 => Some("webRip"),
            5 => Some("dvd"),
            6 => Some("bluray"),
            7 => Some("blurayRaw"),
            _ => None,
        }
    } else {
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
}

fn source_name_to_arr_id(name: &str, is_sonarr: bool) -> Option<i64> {
    let low = name.trim().to_ascii_lowercase();
    if is_sonarr {
        match low.as_str() {
            "television" | "tv" | "hdtv" => Some(1),
            "televisionraw" | "tvraw" | "rawhd" => Some(2),
            "web" | "webdl" | "web-dl" => Some(3),
            "webrip" | "web-rip" => Some(4),
            "dvd" => Some(5),
            "bluray" | "blu-ray" => Some(6),
            "blurayraw" | "blu-rayraw" | "brdisk" => Some(7),
            _ => None,
        }
    } else {
        match low.as_str() {
            "cam" => Some(1),
            "telesync" => Some(2),
            "telecine" => Some(3),
            "workprint" => Some(4),
            "dvd" => Some(5),
            "tv" | "television" | "televisionraw" | "hdtv" => Some(6),
            "webdl" | "web-dl" | "web" => Some(7),
            "webrip" | "web-rip" => Some(8),
            "bluray" | "blu-ray" | "blurayraw" => Some(9),
            _ => None,
        }
    }
}

pub(crate) fn indexer_flag_id_to_name(id: i64) -> Option<&'static str> {
    match id {
        1 => Some("freeleech"),
        2 => Some("halfleech"),
        4 => Some("doubleupload"),
        8 => Some("ptp_golden"),
        16 => Some("ptp_approved"),
        32 => Some("internal"),
        64 => Some("scene"),
        128 => Some("freeleech75"),
        256 => Some("freeleech25"),
        512 => Some("nuked"),
        _ => None,
    }
}

pub(crate) fn indexer_flag_name_to_id(name: &str) -> Option<i64> {
    let clean = name.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    match clean.as_str() {
        "1" | "freeleech" | "g_freeleech" => Some(1),
        "2" | "halfleech" | "g_halfleech" => Some(2),
        "4" | "doubleupload" | "double_upload" | "g_doubleupload" => Some(4),
        "8" | "ptp_golden" => Some(8),
        "16" | "ptp_approved" => Some(16),
        "32" | "internal" | "g_internal" => Some(32),
        "64" | "scene" | "g_scene" => Some(64),
        "128" | "freeleech75" | "g_freeleech75" => Some(128),
        "256" | "freeleech25" | "g_freeleech25" => Some(256),
        "512" | "nuked" | "g_nuked" => Some(512),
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
            .find(|f| {
                f.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(field_name))
            })
            .and_then(|f| f.get("value"))
    } else if let Some(fields_obj) = spec.get("fields").and_then(Value::as_object) {
        fields_obj.get(field_name).or_else(|| {
            fields_obj
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(field_name))
                .map(|(_, v)| v)
        })
    } else {
        None
    }
}

fn condition_to_arr_spec(cond: &FormatCondition, is_sonarr: bool) -> Value {
    let implementation: &str = match cond.condition_type.as_str() {
        "release_title" => "ReleaseTitleSpecification",
        "release_group" => "ReleaseGroupSpecification",
        "edition" => "EditionSpecification",
        "source" => "SourceSpecification",
        "resolution" => "ResolutionSpecification",
        "quality_modifier" => "QualityModifierSpecification",
        "language" | "language_except" => "LanguageSpecification",
        "indexer_flag" => "IndexerFlagSpecification",
        "size" => "SizeSpecification",
        "release_type" => "ReleaseTypeSpecification",
        "year" => "YearSpecification",
        "audio_channels" => "AudioChannelsSpecification",
        other => other,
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
    } else if cond.condition_type == "year" {
        if let Some((mn_s, mx_s)) = cond.pattern.split_once("..") {
            let min_val = mn_s.trim().parse::<i64>().unwrap_or(0);
            let max_val = mx_s.trim().parse::<i64>().unwrap_or(0);
            json!([
                { "name": "min", "value": min_val },
                { "name": "max", "value": max_val },
            ])
        } else if let Ok(exact) = cond.pattern.trim().parse::<i64>() {
            json!([
                { "name": "min", "value": exact },
                { "name": "max", "value": exact },
            ])
        } else {
            json!([{ "name": "value", "value": cond.pattern }])
        }
    } else if cond.condition_type == "language" || cond.condition_type == "language_except" {
        let lang_val = crate::system::LANGUAGES
            .iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(cond.pattern.trim()))
            .map(|(id, _)| Value::from(*id))
            .unwrap_or_else(|| Value::String(cond.pattern.clone()));
        json!([
            { "name": "value", "value": lang_val },
            { "name": "exceptLanguage", "value": cond.condition_type == "language_except" },
        ])
    } else {
        let field_val = match cond.condition_type.as_str() {
            "source" => source_name_to_arr_id(&cond.pattern, is_sonarr)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "resolution" => resolution_name_to_arr_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "quality_modifier" => modifier_name_to_arr_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "indexer_flag" => indexer_flag_name_to_id(&cond.pattern)
                .map(Value::from)
                .unwrap_or_else(|| Value::String(cond.pattern.clone())),
            "release_type" => release_type_name_to_arr_id(&cond.pattern)
                .map(Value::from)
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

fn arr_spec_to_condition(spec: &Value, is_sonarr: bool) -> Option<FormatCondition> {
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
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let (field, is_known) = match impl_name {
        "ReleaseTitleSpecification" => ("release_title".to_string(), true),
        "ReleaseGroupSpecification" => ("release_group".to_string(), true),
        "EditionSpecification" => ("edition".to_string(), true),
        "SourceSpecification" => ("source".to_string(), true),
        "ResolutionSpecification" => ("resolution".to_string(), true),
        "QualityModifierSpecification" => ("quality_modifier".to_string(), true),
        "LanguageSpecification" => ("language".to_string(), true),
        "IndexerFlagSpecification" => ("indexer_flag".to_string(), true),
        "SizeSpecification" => ("size".to_string(), true),
        "ReleaseTypeSpecification" => ("release_type".to_string(), true),
        "YearSpecification" => ("year".to_string(), true),
        "AudioChannelsSpecification" => ("audio_channels".to_string(), true),
        other => (other.to_string(), false),
    };
    let negate = spec.get("negate").and_then(Value::as_bool).unwrap_or(false);
    let required = spec
        .get("required")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let field = if field == "language"
        && extract_arr_field(spec, "exceptLanguage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        "language_except".to_string()
    } else {
        field
    };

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
    } else if field == "year" {
        let min_v = extract_arr_field(spec, "min")
            .map(json_value_to_pattern)
            .filter(|s| !s.trim().is_empty());
        let max_v = extract_arr_field(spec, "max")
            .map(json_value_to_pattern)
            .filter(|s| !s.trim().is_empty());
        match (min_v, max_v) {
            (Some(mn), Some(mx)) if mn == mx => mn,
            (Some(mn), Some(mx)) => format!("{mn}..{mx}"),
            (Some(mn), None) => format!("{mn}.."),
            (None, Some(mx)) => format!("..{mx}"),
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
            ("source", Some(id)) => arr_source_id_to_name(id, is_sonarr)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("resolution", Some(id)) => arr_resolution_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("quality_modifier", Some(id)) => arr_modifier_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("language" | "language_except", Some(id)) => i32::try_from(id)
                .ok()
                .and_then(|id32| {
                    crate::system::LANGUAGES
                        .iter()
                        .find(|(lid, _)| *lid == id32)
                        .map(|(_, lname)| (*lname).to_string())
                })
                .unwrap_or_else(|| id.to_string()),
            ("indexer_flag", Some(id)) => indexer_flag_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            ("release_type", Some(id)) => arr_release_type_id_to_name(id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string()),
            _ => {
                if !is_known && raw_val.is_none() {
                    let min_v = extract_arr_field(spec, "min").map(json_value_to_pattern);
                    let max_v = extract_arr_field(spec, "max").map(json_value_to_pattern);
                    match (min_v, max_v) {
                        (Some(mn), Some(mx)) => format!("{mn}..{mx}"),
                        (Some(mn), None) => format!("{mn}.."),
                        (None, Some(mx)) => format!("..{mx}"),
                        (None, None) => String::new(),
                    }
                } else {
                    raw_val.map(json_value_to_pattern).unwrap_or_default()
                }
            }
        }
    };

    if !is_known && pattern.trim().is_empty() {
        return None;
    }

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

fn cf_to_arr_json(cf: &CustomFormatView, is_sonarr: bool) -> Value {
    let specs: Vec<Value> = cf
        .conditions
        .iter()
        .map(|c| condition_to_arr_spec(c, is_sonarr))
        .collect();
    json!({
        "id": cf.id.as_i64(),
        "name": cf.name,
        "includeCustomFormatWhenRenaming": cf.include_when_renaming,
        "specifications": specs,
    })
}

fn parse_cf_input(body: &Value, is_sonarr: bool) -> Result<SaveCustomFormatInput, ArrError> {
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
        .map(|arr| {
            arr.iter()
                .filter_map(|s| arr_spec_to_condition(s, is_sonarr))
                .collect()
        })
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
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let rows = runtime.quality.list_custom_formats().await?;
    Ok(Json(Value::Array(
        rows.iter().map(|cf| cf_to_arr_json(cf, is_sonarr)).collect(),
    )))
}

pub async fn get_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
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
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let input = parse_cf_input(&body, is_sonarr)?;
    let created = runtime.quality.create_custom_format(input).await?;
    Ok((StatusCode::CREATED, Json(cf_to_arr_json(&created, is_sonarr))))
}

pub async fn update_custom_format(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_object_specs_are_ignored() {
        assert!(arr_spec_to_condition(&json!(null), false).is_none());
        assert!(arr_spec_to_condition(&json!(42), false).is_none());
        assert!(arr_spec_to_condition(&json!("bad"), true).is_none());
    }

    #[test]
    fn sonarr_vs_radarr_source_specification_ids_roundtrip() {
        let sonarr_spec = json!({
            "name": "WEBDL",
            "implementation": "SourceSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 3 }]
        });
        let s_cond = arr_spec_to_condition(&sonarr_spec, true).unwrap();
        assert_eq!(s_cond.condition_type, "source");
        assert_eq!(s_cond.pattern, "web");
        let back_sonarr = condition_to_arr_spec(&s_cond, true);
        assert_eq!(back_sonarr["fields"][0]["value"], 3);
        let back_radarr = condition_to_arr_spec(&s_cond, false);
        assert_eq!(back_radarr["fields"][0]["value"], 7);

        let radarr_bluray = json!({
            "name": "Bluray",
            "implementation": "SourceSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "value", "value": 9 }]
        });
        let r_cond = arr_spec_to_condition(&radarr_bluray, false).unwrap();
        assert_eq!(r_cond.pattern, "bluray");
        assert_eq!(condition_to_arr_spec(&r_cond, false)["fields"][0]["value"], 9);
        assert_eq!(condition_to_arr_spec(&r_cond, true)["fields"][0]["value"], 6);
    }

    #[test]
    fn unknown_spec_is_not_corrupted_into_release_title() {
        let spec = json!({
            "name": "Future Spec",
            "implementation": "SomeFutureSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": 2 }]
        });
        let cond = arr_spec_to_condition(&spec, true).unwrap();
        assert_eq!(cond.condition_type, "SomeFutureSpecification");
        assert_ne!(cond.condition_type, "release_title");
        assert_eq!(cond.pattern, "2");
        let out = condition_to_arr_spec(&cond, true);
        assert_eq!(out["implementation"], "SomeFutureSpecification");
    }

    #[test]
    fn release_type_year_and_audio_channels_roundtrip() {
        let rt = json!({
            "name": "Season Pack",
            "implementation": "ReleaseTypeSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": 3 }]
        });
        let rt_cond = arr_spec_to_condition(&rt, true).unwrap();
        assert_eq!(rt_cond.condition_type, "release_type");
        assert_eq!(rt_cond.pattern, "season_pack");
        assert_eq!(condition_to_arr_spec(&rt_cond, true)["fields"][0]["value"], 3);

        let yr = json!({
            "name": "2020s",
            "implementation": "YearSpecification",
            "negate": false,
            "required": true,
            "fields": [{ "name": "min", "value": 2020 }, { "name": "max", "value": 2025 }]
        });
        let yr_cond = arr_spec_to_condition(&yr, false).unwrap();
        assert_eq!(yr_cond.condition_type, "year");
        assert_eq!(yr_cond.pattern, "2020..2025");
        let yr_out = condition_to_arr_spec(&yr_cond, false);
        assert_eq!(yr_out["fields"][0]["value"], 2020);
        assert_eq!(yr_out["fields"][1]["value"], 2025);

        let ac = json!({
            "name": "5.1 Audio",
            "implementation": "AudioChannelsSpecification",
            "negate": false,
            "required": false,
            "fields": [{ "name": "value", "value": "5\\.1" }]
        });
        let ac_cond = arr_spec_to_condition(&ac, false).unwrap();
        assert_eq!(ac_cond.condition_type, "audio_channels");
        assert_eq!(ac_cond.pattern, "5\\.1");
        assert_eq!(
            condition_to_arr_spec(&ac_cond, false)["fields"][0]["value"],
            "5\\.1"
        );
    }

    #[test]
    fn language_except_language_roundtrips_without_xoring_negate() {
        let spec = json!({
            "name": "Not English",
            "implementation": "LanguageSpecification",
            "negate": false,
            "required": true,
            "fields": [
                { "name": "value", "value": 1 },
                { "name": "exceptLanguage", "value": true }
            ]
        });
        let cond = arr_spec_to_condition(&spec, false).unwrap();
        assert_eq!(cond.condition_type, "language_except");
        assert_eq!(cond.pattern, "English");
        assert!(!cond.negate);
        let out = condition_to_arr_spec(&cond, false);
        assert_eq!(out["implementation"], "LanguageSpecification");
        assert_eq!(out["negate"], false);
        assert_eq!(out["fields"][1]["name"], "exceptLanguage");
        assert_eq!(out["fields"][1]["value"], true);

        let double_neg = json!({
            "name": "Double Neg",
            "implementation": "LanguageSpecification",
            "negate": true,
            "required": true,
            "fields": [
                { "name": "value", "value": 8 },
                { "name": "exceptLanguage", "value": true }
            ]
        });
        let cond2 = arr_spec_to_condition(&double_neg, true).unwrap();
        assert_eq!(cond2.condition_type, "language_except");
        assert_eq!(cond2.pattern, "Japanese");
        assert!(cond2.negate);
        let out2 = condition_to_arr_spec(&cond2, true);
        assert_eq!(out2["negate"], true);
        assert_eq!(out2["fields"][1]["value"], true);
    }

    #[test]
    fn indexer_flag_specification_roundtrips_integer_bitmask() {
        for (bitmask, expected_name) in [
            (1, "freeleech"),
            (2, "halfleech"),
            (4, "doubleupload"),
            (8, "ptp_golden"),
            (16, "ptp_approved"),
            (32, "internal"),
            (64, "scene"),
            (128, "freeleech75"),
            (256, "freeleech25"),
            (512, "nuked"),
        ] {
            let spec = json!({
                "name": "Flag",
                "implementation": "IndexerFlagSpecification",
                "negate": false,
                "required": true,
                "fields": [{ "name": "value", "value": bitmask }]
            });
            let cond = arr_spec_to_condition(&spec, false).unwrap();
            assert_eq!(cond.condition_type, "indexer_flag");
            assert_eq!(cond.pattern, expected_name);
            let out = condition_to_arr_spec(&cond, false);
            assert_eq!(out["fields"][0]["value"], bitmask);
        }
    }
}
