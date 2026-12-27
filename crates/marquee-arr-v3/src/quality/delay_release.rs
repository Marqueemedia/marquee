//! Arr v3 `/delayprofile` and `/releaseprofile` CRUD compatibility handlers.
//!
//! Owns translating Radarr/Sonarr delay-profile protocol timers/bypasses and Sonarr release-profile
//! term rules into `QualityService` inputs and DTOs. Does *not* own delayed-grab scheduling or
//! release-profile evaluation (`marquee-core::acquisition`, `marquee-domain::quality`).
//! Invariant: requires pre-body `system.settings` on mutations, scopes all reads/writes by resolved
//! `ArrScope` (including `ArrScope::Library`), preserves non-Arr fields on PUT, audits deletes, and clamps bounds safely.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, DelayProfileView, PreferredProtocol, ReleaseProfileView, SaveDelayProfileInput,
    SaveReleaseProfileInput,
};
use marquee_domain::{
    DelayProfileId, IndexerId, MediaType, ReleaseProfileId, RuleMediaScope, TagId,
};

use super::{MAX_RELEASE_TERMS, MAX_TAG_IDS};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrRequireSystemSettings, ArrScopeExt,
    resolve_scope_media_types,
};

fn default_rule_media_type(allowed_mts: &Option<Vec<MediaType>>) -> RuleMediaScope {
    let Some(mts) = allowed_mts else {
        return RuleMediaScope::Any;
    };
    if mts.contains(&MediaType::Movie)
        && (mts.contains(&MediaType::Series) || mts.contains(&MediaType::Anime))
    {
        RuleMediaScope::Any
    } else if mts.contains(&MediaType::Movie) {
        RuleMediaScope::Movie
    } else if mts.len() == 1 && mts[0] == MediaType::Anime {
        RuleMediaScope::Anime
    } else {
        RuleMediaScope::Series
    }
}

fn rule_visible_in_scope(
    rule_scope: RuleMediaScope,
    allowed_mts: &Option<Vec<MediaType>>,
) -> bool {
    let Some(mts) = allowed_mts else {
        return true;
    };
    match rule_scope {
        RuleMediaScope::Any => true,
        RuleMediaScope::Movie => mts.contains(&MediaType::Movie),
        RuleMediaScope::Series | RuleMediaScope::Anime => {
            mts.contains(&MediaType::Series) || mts.contains(&MediaType::Anime)
        }
    }
}

// ---------------------------------------------------------------------------
// Delay Profiles (`/delayprofile`)
// ---------------------------------------------------------------------------

fn delay_to_arr_json(dp: &DelayProfileView) -> Value {
    let pref = match dp.preferred_protocol {
        PreferredProtocol::Usenet => "usenet",
        PreferredProtocol::Torrent => "torrent",
        PreferredProtocol::None => "none",
    };
    json!({
        "id": dp.id.as_i64(),
        "enableUsenet": dp.enable_usenet,
        "enableTorrent": dp.enable_torrent,
        "preferredProtocol": pref,
        "usenetDelay": dp.usenet_delay_mins,
        "torrentDelay": dp.torrent_delay_mins,
        "bypassIfHighestQuality": dp.bypass_if_highest_quality,
        "bypassIfAboveCustomFormatScore": dp.bypass_if_above_cf_score.is_some(),
        "minimumCustomFormatScore": dp.bypass_if_above_cf_score.unwrap_or(0),
        "order": dp.priority,
        "tags": dp.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
    })
}

fn clamp_i32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn parse_non_neg_delay(v: Option<&Value>, field: &str) -> Result<i32, ArrError> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(raw) => {
            let n = raw
                .as_i64()
                .ok_or_else(|| ArrError::bad_request(format!("'{field}' must be an integer")))?;
            if n < 0 {
                return Err(ArrError::bad_request(format!(
                    "'{field}' must be non-negative"
                )));
            }
            Ok(n.min(i64::from(i32::MAX)) as i32)
        }
    }
}

fn parse_tag_ids(v: Option<&Value>) -> Result<Vec<TagId>, ArrError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_TAG_IDS {
                return Err(ArrError::bad_request(format!(
                    "'tags' cannot exceed {MAX_TAG_IDS} entries"
                )));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let id = item
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| ArrError::bad_request("Each entry in 'tags' must be a positive integer"))?;
                out.push(TagId::new(id));
            }
            Ok(out)
        }
        Some(_) => Err(ArrError::bad_request("'tags' must be a JSON array")),
    }
}

fn parse_delay_input(
    body: &Value,
    default_media_type: RuleMediaScope,
    existing: Option<&DelayProfileView>,
) -> Result<SaveDelayProfileInput, ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request(
            "Delay profile payload must be a JSON object",
        ));
    }
    let pref = match body.get("preferredProtocol") {
        None | Some(Value::Null) => PreferredProtocol::Usenet,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "torrent" => PreferredProtocol::Torrent,
            "usenet" => PreferredProtocol::Usenet,
            "none" => PreferredProtocol::None,
            _ => {
                return Err(ArrError::bad_request(
                    "'preferredProtocol' must be 'usenet', 'torrent', or 'none'",
                ));
            }
        },
        Some(_) => {
            return Err(ArrError::bad_request(
                "'preferredProtocol' must be a string",
            ));
        }
    };
    let bypass_cf = body
        .get("bypassIfAboveCustomFormatScore")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let min_cf = body
        .get("minimumCustomFormatScore")
        .and_then(Value::as_i64)
        .map(clamp_i32);
    let tag_ids = parse_tag_ids(body.get("tags"))?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| existing.map(|e| e.name.clone()))
        .unwrap_or_else(|| format!("Delay Profile ({})", pref.as_str()));
    let enable_usenet = body
        .get("enableUsenet")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let enable_torrent = body
        .get("enableTorrent")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let usenet_delay_mins = parse_non_neg_delay(body.get("usenetDelay"), "usenetDelay")?;
    let torrent_delay_mins = parse_non_neg_delay(body.get("torrentDelay"), "torrentDelay")?;

    Ok(SaveDelayProfileInput {
        name,
        priority: clamp_i32(body.get("order").and_then(Value::as_i64).unwrap_or(1)),
        enabled: enable_usenet || enable_torrent,
        is_default: existing.map_or_else(|| tag_ids.is_empty(), |e| e.is_default),
        media_type: existing.map_or(default_media_type, |e| e.media_type),
        enable_usenet,
        enable_torrent,
        preferred_protocol: pref,
        usenet_delay_mins,
        torrent_delay_mins,
        fallback_protocol_delay_mins: existing.map_or(0, |e| e.fallback_protocol_delay_mins),
        min_usenet_age_mins: existing.map_or(0, |e| e.min_usenet_age_mins),
        bypass_if_highest_quality: body
            .get("bypassIfHighestQuality")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        bypass_if_above_cf_score: if bypass_cf {
            Some(min_cf.unwrap_or(0))
        } else {
            None
        },
        tag_ids,
    })
}

pub async fn list_delay_profiles(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let rows = runtime.quality.list_delay_profiles().await?;
    Ok(Json(Value::Array(
        rows.iter()
            .filter(|dp| rule_visible_in_scope(dp.media_type, &allowed_mts))
            .map(delay_to_arr_json)
            .collect(),
    )))
}

pub async fn get_delay_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let row = runtime
        .quality
        .get_delay_profile(DelayProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(row.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!("Delay profile {id} not found")));
    }
    Ok(Json(delay_to_arr_json(&row)))
}

pub async fn create_delay_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let input = parse_delay_input(&body, default_rule_media_type(&allowed_mts), None)?;
    let created = runtime.quality.create_delay_profile(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "delay_profile.created",
            None,
            audit_ctx,
            Some(json!({
                "delay_profile_id": created.id.as_i64(),
                "name": created.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok((StatusCode::CREATED, Json(delay_to_arr_json(&created))))
}

pub async fn update_delay_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_delay_profile(DelayProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(existing.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!("Delay profile {id} not found")));
    }
    let input = parse_delay_input(&body, existing.media_type, Some(&existing))?;
    let updated = runtime
        .quality
        .update_delay_profile(DelayProfileId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "delay_profile.updated",
            None,
            audit_ctx,
            Some(json!({
                "delay_profile_id": updated.id.as_i64(),
                "name": updated.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(delay_to_arr_json(&updated)))
}

pub async fn delete_delay_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_delay_profile(DelayProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(existing.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!("Delay profile {id} not found")));
    }
    runtime
        .quality
        .delete_delay_profile(DelayProfileId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "delay_profile.deleted",
            None,
            audit_ctx,
            Some(json!({ "delay_profile_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Release Profiles (`/releaseprofile`)
// ---------------------------------------------------------------------------

fn release_profile_to_arr_json(rp: &ReleaseProfileView) -> Value {
    json!({
        "id": rp.id.as_i64(),
        "name": rp.name,
        "enabled": rp.enabled,
        "required": rp.required,
        "ignored": rp.ignored,
        "indexerId": rp.indexer_id.map(|i| i.as_i64()).unwrap_or(0),
        "tags": rp.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
    })
}

fn parse_release_profile_input(
    body: &Value,
    default_media_type: RuleMediaScope,
    existing: Option<&ReleaseProfileView>,
) -> Result<SaveReleaseProfileInput, ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request(
            "Release profile payload must be a JSON object",
        ));
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| existing.map(|e| e.name.clone()))
        .unwrap_or_else(|| "Release Profile".to_string());
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let required = parse_string_or_array(body.get("required"), "required")?;
    let ignored = parse_string_or_array(body.get("ignored"), "ignored")?;
    let indexer_id = match body.get("indexerId") {
        None | Some(Value::Null) => None,
        Some(raw) => {
            let id = raw
                .as_i64()
                .ok_or_else(|| ArrError::bad_request("'indexerId' must be an integer"))?;
            if id < 0 {
                return Err(ArrError::bad_request(
                    "'indexerId' must be non-negative",
                ));
            }
            (id > 0).then(|| IndexerId::new(id))
        }
    };
    let tag_ids = parse_tag_ids(body.get("tags"))?;

    Ok(SaveReleaseProfileInput {
        name,
        enabled,
        media_type: existing.map_or(default_media_type, |e| e.media_type),
        required,
        ignored,
        indexer_id,
        tag_ids,
    })
}

fn parse_string_or_array(v: Option<&Value>, field: &str) -> Result<Vec<String>, ArrError> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_RELEASE_TERMS {
                return Err(ArrError::bad_request(format!(
                    "'{field}' cannot exceed {MAX_RELEASE_TERMS} entries"
                )));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| ArrError::bad_request(format!("Each entry in '{field}' must be a string")))?;
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
            Ok(out)
        }
        Some(Value::String(s)) => {
            let raw: Vec<&str> = s.split(',').collect();
            if raw.len() > MAX_RELEASE_TERMS {
                return Err(ArrError::bad_request(format!(
                    "'{field}' cannot exceed {MAX_RELEASE_TERMS} entries"
                )));
            }
            Ok(raw
                .into_iter()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect())
        }
        Some(_) => Err(ArrError::bad_request(format!(
            "'{field}' must be a string or array of strings"
        ))),
    }
}

pub async fn list_release_profiles(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let rows = runtime.quality.list_release_profiles().await?;
    Ok(Json(Value::Array(
        rows.iter()
            .filter(|rp| rule_visible_in_scope(rp.media_type, &allowed_mts))
            .map(release_profile_to_arr_json)
            .collect(),
    )))
}

pub async fn get_release_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let row = runtime
        .quality
        .get_release_profile(ReleaseProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(row.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!(
            "Release profile {id} not found"
        )));
    }
    Ok(Json(release_profile_to_arr_json(&row)))
}

pub async fn create_release_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let input = parse_release_profile_input(&body, default_rule_media_type(&allowed_mts), None)?;
    let created = runtime.quality.create_release_profile(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "release_profile.created",
            None,
            audit_ctx,
            Some(json!({
                "release_profile_id": created.id.as_i64(),
                "name": created.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok((
        StatusCode::CREATED,
        Json(release_profile_to_arr_json(&created)),
    ))
}

pub async fn update_release_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_release_profile(ReleaseProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(existing.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!(
            "Release profile {id} not found"
        )));
    }
    let input = parse_release_profile_input(&body, existing.media_type, Some(&existing))?;
    let updated = runtime
        .quality
        .update_release_profile(ReleaseProfileId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "release_profile.updated",
            None,
            audit_ctx,
            Some(json!({
                "release_profile_id": updated.id.as_i64(),
                "name": updated.name,
                "via": "arr_v3",
            })),
        )
        .await;
    Ok(Json(release_profile_to_arr_json(&updated)))
}

pub async fn delete_release_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_release_profile(ReleaseProfileId::new(id))
        .await?;
    if !rule_visible_in_scope(existing.media_type, &allowed_mts) {
        return Err(ArrError::not_found(format!(
            "Release profile {id} not found"
        )));
    }
    runtime
        .quality
        .delete_release_profile(ReleaseProfileId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "release_profile.deleted",
            None,
            audit_ctx,
            Some(json!({ "release_profile_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_profile_clamps_bounds_and_defaults_bypass_cf_score() {
        let parsed = parse_delay_input(
            &json!({
                "preferredProtocol": "torrent",
                "usenetDelay": 0,
                "torrentDelay": 9_999_999_999_i64,
                "bypassIfAboveCustomFormatScore": true
            }),
            RuleMediaScope::Movie,
            None,
        )
        .unwrap();
        assert_eq!(parsed.usenet_delay_mins, 0);
        assert_eq!(parsed.torrent_delay_mins, i32::MAX);
        assert_eq!(parsed.bypass_if_above_cf_score, Some(0));
        assert_eq!(parsed.media_type, RuleMediaScope::Movie);

        assert!(
            parse_delay_input(
                &json!({ "preferredProtocol": "torrent", "usenetDelay": -50 }),
                RuleMediaScope::Movie,
                None
            )
            .is_err()
        );
        assert!(
            parse_delay_input(
                &json!({ "preferredProtocol": "pigeon" }),
                RuleMediaScope::Movie,
                None
            )
            .is_err()
        );
        assert!(parse_delay_input(&json!([]), RuleMediaScope::Movie, None).is_err());
    }
}
