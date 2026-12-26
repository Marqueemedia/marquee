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

use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrRequireSystemSettings, ArrScopeExt,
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

fn clamp_non_neg_i32(v: i64) -> i32 {
    v.clamp(0, i64::from(i32::MAX)) as i32
}

fn parse_delay_input(
    body: &Value,
    default_media_type: RuleMediaScope,
    existing: Option<&DelayProfileView>,
) -> SaveDelayProfileInput {
    let pref = match body
        .get("preferredProtocol")
        .and_then(Value::as_str)
        .unwrap_or("usenet")
        .to_ascii_lowercase()
        .as_str()
    {
        "torrent" => PreferredProtocol::Torrent,
        "usenet" => PreferredProtocol::Usenet,
        _ => PreferredProtocol::None,
    };
    let bypass_cf = body
        .get("bypassIfAboveCustomFormatScore")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let min_cf = body
        .get("minimumCustomFormatScore")
        .and_then(Value::as_i64)
        .map(clamp_i32);
    let tag_ids: Vec<TagId> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default();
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

    SaveDelayProfileInput {
        name,
        priority: clamp_i32(body.get("order").and_then(Value::as_i64).unwrap_or(1)),
        enabled: enable_usenet || enable_torrent,
        is_default: existing.map_or_else(|| tag_ids.is_empty(), |e| e.is_default),
        media_type: existing.map_or(default_media_type, |e| e.media_type),
        enable_usenet,
        enable_torrent,
        preferred_protocol: pref,
        usenet_delay_mins: clamp_non_neg_i32(
            body.get("usenetDelay").and_then(Value::as_i64).unwrap_or(0),
        ),
        torrent_delay_mins: clamp_non_neg_i32(
            body.get("torrentDelay")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        ),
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
    }
}

pub async fn list_delay_profiles(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let created = runtime
        .quality
        .create_delay_profile(parse_delay_input(
            &body,
            default_rule_media_type(&allowed_mts),
            None,
        ))
        .await?;
    Ok((StatusCode::CREATED, Json(delay_to_arr_json(&created))))
}

pub async fn update_delay_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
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
    let updated = runtime
        .quality
        .update_delay_profile(
            DelayProfileId::new(id),
            parse_delay_input(&body, existing.media_type, Some(&existing)),
        )
        .await?;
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
) -> SaveReleaseProfileInput {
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
    let required = parse_string_or_array(body.get("required"));
    let ignored = parse_string_or_array(body.get("ignored"));
    let indexer_id = body
        .get("indexerId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .map(IndexerId::new);
    let tag_ids: Vec<TagId> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .filter(|v| *v > 0)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default();

    SaveReleaseProfileInput {
        name,
        enabled,
        media_type: existing.map_or(default_media_type, |e| e.media_type),
        required,
        ignored,
        indexer_id,
        tag_ids,
    }
}

fn parse_string_or_array(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

pub async fn list_release_profiles(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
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
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let allowed_mts = resolve_scope_media_types(&runtime, scope).await?;
    let created = runtime
        .quality
        .create_release_profile(parse_release_profile_input(
            &body,
            default_rule_media_type(&allowed_mts),
            None,
        ))
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(release_profile_to_arr_json(&created)),
    ))
}

pub async fn update_release_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(_principal): ArrRequireSystemSettings,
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
    let updated = runtime
        .quality
        .update_release_profile(
            ReleaseProfileId::new(id),
            parse_release_profile_input(&body, existing.media_type, Some(&existing)),
        )
        .await?;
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
                "usenetDelay": -50,
                "torrentDelay": 9_999_999_999_i64,
                "bypassIfAboveCustomFormatScore": true
            }),
            RuleMediaScope::Movie,
            None,
        );
        assert_eq!(parsed.usenet_delay_mins, 0);
        assert_eq!(parsed.torrent_delay_mins, i32::MAX);
        assert_eq!(parsed.bypass_if_above_cf_score, Some(0));
        assert_eq!(parsed.media_type, RuleMediaScope::Movie);
    }
}
