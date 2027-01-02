//! Arr v3 `/qualityprofile` and `/qualityprofile/schema` CRUD compatibility handlers.
//!
//! Owns translating between Marquee's highest-first `QualityTierConfig` + `format_scores` model
//! and Arr's lowest-first grouped `items[]` + `formatItems[]` wire format. Does *not* own profile
//! scoring/upgrades (`marquee-domain::quality`) or persistence (`marquee-core::quality`).
//! Invariant: requires `library.view` for reads, `system.settings` for writes, and infers scope media type safely.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, CustomFormatView, QualityProfileView, SaveQualityProfileInput,
};
use marquee_domain::quality::{
    CANONICAL_QUALITIES, QualityTierConfig, normalize_external_quality,
};
use marquee_domain::{
    CustomFormatId, MediaType, ProfileMode, QualityProfileId, VirtualMediaType,
};

use super::{
    MAX_FORMAT_SCORES, MAX_QUALITIES, canonical_quality_id, quality_name_from_arr_id,
    quality_object_json,
};
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrRequireLibraryView, ArrRequireSystemSettings, ArrScope,
    ArrScopeExt,
};

fn arr_language_json(lang: &str) -> Value {
    let trimmed = lang.trim();
    if let Some((id, name)) = crate::system::LANGUAGES
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(trimmed))
    {
        json!({ "id": id, "name": name })
    } else {
        json!({ "id": -1, "name": "Any" })
    }
}

fn profile_to_arr_json(p: &QualityProfileView, all_cfs: &[CustomFormatView]) -> Value {
    // Arr lists qualities from lowest to highest rank (reverse of Marquee's highest-first order),
    // coalescing contiguous qualities sharing the same `group` into Arr quality groups.
    let mut items: Vec<Value> = Vec::new();
    let mut next_group_id: i32 = 1000;
    let mut cutoff_id = canonical_quality_id(&p.cutoff_quality);

    let rev_qualities: Vec<&QualityTierConfig> = p.qualities.iter().rev().collect();
    let mut idx = 0;
    while idx < rev_qualities.len() {
        let q = rev_qualities[idx];
        if let Some(ref gname) = q.group {
            let gid = next_group_id;
            next_group_id += 1;
            let mut members = Vec::new();
            while idx < rev_qualities.len()
                && rev_qualities[idx].group.as_deref() == Some(gname.as_str())
            {
                members.push(rev_qualities[idx]);
                idx += 1;
            }
            let group_allowed = members.iter().any(|m| m.allowed);
            let group_is_cutoff = p.cutoff_quality.eq_ignore_ascii_case(gname)
                || members
                    .iter()
                    .any(|m| m.name.eq_ignore_ascii_case(&p.cutoff_quality));
            if group_is_cutoff {
                cutoff_id = gid;
            }
            let sub_items: Vec<Value> = members
                .iter()
                .map(|member| {
                    json!({
                        "quality": quality_object_json(&member.name),
                        "items": [],
                        "allowed": member.allowed,
                    })
                })
                .collect();
            items.push(json!({
                "id": gid,
                "name": gname,
                "items": sub_items,
                "allowed": group_allowed,
            }));
        } else {
            items.push(json!({
                "quality": quality_object_json(&q.name),
                "items": [],
                "allowed": q.allowed,
            }));
            idx += 1;
        }
    }

    let format_items: Vec<Value> = all_cfs
        .iter()
        .map(|cf| {
            let score = p.format_scores.get(&cf.id).copied().unwrap_or(0);
            json!({
                "format": cf.id.as_i64(),
                "name": cf.name,
                "score": score,
            })
        })
        .collect();

    let effective_language = p
        .simple_config
        .as_ref()
        .filter(|c| c.enabled && c.foreign_audio_policy.eq_ignore_ascii_case("require_primary"))
        .map(|c| c.primary_language.as_str())
        .unwrap_or(p.language.as_str());
    let domain_prof = marquee_core::quality::profile_view_to_domain(p);
    let effective_cutoff_score = domain_prof.effective_cutoff_format_score_with_seadex(false);
    let effective_min_upgrade = domain_prof.effective_min_upgrade_increment();

    json!({
        "id": p.id.as_i64(),
        "name": p.name,
        "upgradeAllowed": p.upgrade_allowed,
        "cutoff": cutoff_id,
        "items": items,
        "minFormatScore": p.min_format_score,
        "cutoffFormatScore": effective_cutoff_score,
        "minUpgradeFormatScore": effective_min_upgrade,
        "formatItems": format_items,
        "language": arr_language_json(effective_language),
    })
}

fn resolve_arr_quality_name(qobj: &serde_json::Map<String, Value>) -> Option<String> {
    qobj.get("name")
        .and_then(Value::as_str)
        .and_then(normalize_external_quality)
        .or_else(|| {
            qobj.get("id")
                .and_then(Value::as_i64)
                .and_then(|id| i32::try_from(id).ok())
                .and_then(quality_name_from_arr_id)
                .map(str::to_string)
        })
}

fn parse_quality_profile_input(
    body: &Value,
    media_type: VirtualMediaType,
    existing: Option<&QualityProfileView>,
) -> Result<SaveQualityProfileInput, ArrError> {
    let existing_qualities = existing.map(|e| e.qualities.as_slice());
    if !body.is_object() {
        return Err(ArrError::bad_request(
            "Quality profile payload must be a JSON object",
        ));
    }
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Quality profile 'name' is required"))?
        .to_string();

    let upgrade_allowed = body
        .get("upgradeAllowed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let min_format_score = body
        .get("minFormatScore")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let cutoff_format_score = body
        .get("cutoffFormatScore")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let min_upgrade_increment = body
        .get("minUpgradeFormatScore")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .clamp(1, i64::from(i32::MAX)) as i32;

    let find_existing_limits = |qname: &str| {
        existing_qualities
            .and_then(|qs| qs.iter().find(|eq| eq.name.eq_ignore_ascii_case(qname)))
            .map(|eq| (eq.min_mb_per_min, eq.max_mb_per_min, eq.preferred_mb_per_min))
            .unwrap_or((None, None, None))
    };

    // Parse items (Arr sends lowest-first; we store highest-first).
    let mut qualities_rev: Vec<QualityTierConfig> = Vec::new();
    let mut group_id_to_first_quality: BTreeMap<i64, String> = BTreeMap::new();
    let mut quality_id_to_name: BTreeMap<i64, String> = BTreeMap::new();
    let items_present = match body.get("items") {
        None | Some(Value::Null) => false,
        Some(Value::Array(items)) => {
            for entry in items {
                if !entry.is_object() {
                    return Err(ArrError::bad_request(
                        "Each quality profile 'items' entry must be a JSON object",
                    ));
                }
                let allowed = entry
                    .get("allowed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(qobj) = entry.get("quality").and_then(Value::as_object) {
                    if let Some(cname) = resolve_arr_quality_name(qobj) {
                        if qualities_rev.len() >= MAX_QUALITIES {
                            return Err(ArrError::bad_request(format!(
                                "Quality profile cannot exceed {MAX_QUALITIES} quality entries"
                            )));
                        }
                        if let Some(qid) = qobj.get("id").and_then(Value::as_i64) {
                            quality_id_to_name
                                .entry(qid)
                                .or_insert_with(|| cname.clone());
                        }
                        let (min_mb, max_mb, pref_mb) = find_existing_limits(&cname);
                        qualities_rev.push(QualityTierConfig {
                            name: cname,
                            allowed,
                            min_mb_per_min: min_mb,
                            max_mb_per_min: max_mb,
                            preferred_mb_per_min: pref_mb,
                            group: None,
                        });
                    }
                } else if let Some(sub_items) = entry.get("items").and_then(Value::as_array) {
                    let group_name = entry
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let group_id = entry.get("id").and_then(Value::as_i64);
                    for sub in sub_items {
                        if let Some(qobj) = sub.get("quality").and_then(Value::as_object)
                            && let Some(cname) = resolve_arr_quality_name(qobj)
                        {
                            if qualities_rev.len() >= MAX_QUALITIES {
                                return Err(ArrError::bad_request(format!(
                                    "Quality profile cannot exceed {MAX_QUALITIES} quality entries"
                                )));
                            }
                            if let Some(gid) = group_id {
                                group_id_to_first_quality
                                    .entry(gid)
                                    .or_insert_with(|| cname.clone());
                            }
                            if let Some(qid) = qobj.get("id").and_then(Value::as_i64) {
                                quality_id_to_name
                                    .entry(qid)
                                    .or_insert_with(|| cname.clone());
                            }
                            let (min_mb, max_mb, pref_mb) = find_existing_limits(&cname);
                            qualities_rev.push(QualityTierConfig {
                                name: cname,
                                allowed,
                                min_mb_per_min: min_mb,
                                max_mb_per_min: max_mb,
                                preferred_mb_per_min: pref_mb,
                                group: group_name.clone(),
                            });
                        }
                    }
                }
            }
            true
        }
        Some(_) => {
            return Err(ArrError::bad_request(
                "Quality profile 'items' must be a JSON array",
            ));
        }
    };

    qualities_rev.reverse();
    // Deduplicate while preserving rank order and merging `allowed` across Arr alias tiers.
    let mut seen_idx: BTreeMap<String, usize> = BTreeMap::new();
    let mut qualities: Vec<QualityTierConfig> = Vec::with_capacity(qualities_rev.len());
    for q in qualities_rev {
        if let Some(&pos) = seen_idx.get(&q.name) {
            qualities[pos].allowed |= q.allowed;
        } else {
            seen_idx.insert(q.name.clone(), qualities.len());
            qualities.push(q);
        }
    }
    if qualities.is_empty() {
        if items_present {
            return Err(ArrError::bad_request(
                "Quality profile 'items' must contain at least one valid quality tier",
            ));
        }
        qualities = CANONICAL_QUALITIES
            .iter()
            .map(|q| {
                let (min_mb, max_mb, pref_mb) = find_existing_limits(q);
                QualityTierConfig {
                    name: (*q).to_string(),
                    allowed: true,
                    min_mb_per_min: min_mb,
                    max_mb_per_min: max_mb,
                    preferred_mb_per_min: pref_mb,
                    group: None,
                }
            })
            .collect();
    }

    let cutoff_quality = body
        .get("cutoff")
        .and_then(Value::as_i64)
        .and_then(|cid| {
            group_id_to_first_quality
                .get(&cid)
                .cloned()
                .or_else(|| quality_id_to_name.get(&cid).cloned())
                .or_else(|| {
                    i32::try_from(cid)
                        .ok()
                        .and_then(quality_name_from_arr_id)
                        .map(str::to_string)
                })
        })
        .or_else(|| {
            qualities
                .iter()
                .find(|q| q.allowed)
                .map(|q| q.name.clone())
        })
        .unwrap_or_else(|| qualities[0].name.clone());

    let mut format_scores: BTreeMap<CustomFormatId, i32> = BTreeMap::new();
    match body.get("formatItems") {
        None | Some(Value::Null) => {
            if let Some(ex) = existing {
                format_scores = ex.format_scores.clone();
            }
        }
        Some(Value::Array(fitems)) => {
            if fitems.len() > MAX_FORMAT_SCORES {
                return Err(ArrError::bad_request(format!(
                    "Quality profile 'formatItems' cannot exceed {MAX_FORMAT_SCORES} entries"
                )));
            }
            for fi in fitems {
                if !fi.is_object() {
                    return Err(ArrError::bad_request(
                        "Each entry in 'formatItems' must be a JSON object",
                    ));
                }
                let fid = fi
                    .get("format")
                    .and_then(Value::as_i64)
                    .filter(|v| *v > 0)
                    .ok_or_else(|| {
                        ArrError::bad_request(
                            "Each entry in 'formatItems' requires a positive integer 'format' ID",
                        )
                    })?;
                if let Some(score) = fi.get("score").and_then(Value::as_i64)
                    && score != 0
                {
                    let clamped = score.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
                    format_scores.insert(CustomFormatId::new(fid), clamped);
                }
            }
        }
        Some(_) => {
            return Err(ArrError::bad_request(
                "Quality profile 'formatItems' must be a JSON array",
            ));
        }
    }

    let language = body
        .get("language")
        .and_then(|v| {
            v.get("name")
                .and_then(Value::as_str)
                .or_else(|| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    v.get("id")
                        .and_then(Value::as_i64)
                        .and_then(|id| i32::try_from(id).ok())
                        .and_then(|id32| {
                            crate::system::LANGUAGES
                                .iter()
                                .find(|(lid, _)| *lid == id32)
                                .map(|(_, name)| (*name).to_string())
                        })
                })
        })
        .unwrap_or_else(|| "any".to_string());

    Ok(SaveQualityProfileInput {
        name,
        default_label: existing.and_then(|e| e.default_label.clone()),
        media_type,
        language,
        mode: ProfileMode::Advanced,
        upgrade_allowed,
        cutoff_quality,
        min_format_score,
        cutoff_format_score,
        min_upgrade_increment,
        qualities,
        format_scores,
        simple_config: None,
    })
}

fn default_media_type_for_scope(
    scope: ArrScope,
    library_media_type: Option<MediaType>,
) -> VirtualMediaType {
    match scope {
        ArrScope::Radarr => VirtualMediaType::Movie,
        ArrScope::Sonarr => VirtualMediaType::Series,
        ArrScope::Unified => VirtualMediaType::Any,
        ArrScope::Library(_) => match library_media_type {
            Some(MediaType::Movie) => VirtualMediaType::Movie,
            Some(MediaType::Series) => VirtualMediaType::Series,
            Some(MediaType::Anime) => VirtualMediaType::Anime,
            None => VirtualMediaType::Any,
        },
    }
}

fn profile_matches_resolved_scope(
    scope: ArrScope,
    library_media_type: Option<MediaType>,
    profile_media_type: VirtualMediaType,
) -> bool {
    if profile_media_type == VirtualMediaType::Any {
        return true;
    }
    match scope {
        ArrScope::Unified => true,
        ArrScope::Radarr => profile_media_type == VirtualMediaType::Movie,
        ArrScope::Sonarr => matches!(
            profile_media_type,
            VirtualMediaType::Series | VirtualMediaType::Anime
        ),
        ArrScope::Library(_) => match library_media_type {
            Some(MediaType::Movie) => profile_media_type == VirtualMediaType::Movie,
            Some(MediaType::Series) => profile_media_type == VirtualMediaType::Series,
            Some(MediaType::Anime) => matches!(
                profile_media_type,
                VirtualMediaType::Anime | VirtualMediaType::Series
            ),
            None => false,
        },
    }
}

async fn resolve_scope_library_media_type(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Option<MediaType>, ArrError> {
    match scope {
        ArrScope::Library(lib_id) => Ok(Some(runtime.libraries.get(lib_id).await?.media_type)),
        _ => Ok(None),
    }
}

pub async fn list_quality_profiles(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
) -> Result<Json<Value>, ArrError> {
    let lib_media_type = resolve_scope_library_media_type(&runtime, scope).await?;
    let profiles = runtime.quality.list_profiles().await?;
    let cfs = runtime.quality.list_custom_formats().await?;
    let mut out = Vec::with_capacity(profiles.len());
    for p in &profiles {
        if profile_matches_resolved_scope(scope, lib_media_type, p.media_type) {
            out.push(profile_to_arr_json(p, &cfs));
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn quality_profile_schema(
    State(runtime): State<Arc<AppRuntime>>,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
) -> Result<Json<Value>, ArrError> {
    let cfs = runtime.quality.list_custom_formats().await?;
    let items: Vec<Value> = CANONICAL_QUALITIES
        .iter()
        .rev()
        .map(|q| {
            json!({
                "quality": quality_object_json(q),
                "items": [],
                "allowed": false,
            })
        })
        .collect();
    let format_items: Vec<Value> = cfs
        .iter()
        .map(|cf| {
            json!({
                "format": cf.id.as_i64(),
                "name": cf.name,
                "score": 0,
            })
        })
        .collect();
    Ok(Json(json!({
        "name": "",
        "upgradeAllowed": true,
        "cutoff": 1,
        "items": items,
        "minFormatScore": 0,
        "cutoffFormatScore": 0,
        "minUpgradeFormatScore": 1,
        "formatItems": format_items,
        "language": { "id": 1, "name": "English" },
    })))
}

pub async fn get_quality_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let lib_media_type = resolve_scope_library_media_type(&runtime, scope).await?;
    let p = runtime
        .quality
        .get_profile(QualityProfileId::new(id))
        .await?;
    if !profile_matches_resolved_scope(scope, lib_media_type, p.media_type) {
        return Err(ArrError::not_found(format!(
            "Quality profile {id} not found in scope"
        )));
    }
    let cfs = runtime.quality.list_custom_formats().await?;
    Ok(Json(profile_to_arr_json(&p, &cfs)))
}

pub async fn create_quality_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let lib_media_type = resolve_scope_library_media_type(&runtime, scope).await?;
    let input = parse_quality_profile_input(
        &body,
        default_media_type_for_scope(scope, lib_media_type),
        None,
    )?;
    let created = runtime.quality.create_profile(input).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "quality_profile.created",
            None,
            audit_ctx,
            Some(json!({
                "quality_profile_id": created.id.as_i64(),
                "name": created.name,
                "via": "arr_v3",
            })),
        )
        .await;
    let cfs = runtime.quality.list_custom_formats().await?;
    Ok((StatusCode::CREATED, Json(profile_to_arr_json(&created, &cfs))))
}

pub async fn update_quality_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let lib_media_type = resolve_scope_library_media_type(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_profile(QualityProfileId::new(id))
        .await?;
    if !profile_matches_resolved_scope(scope, lib_media_type, existing.media_type) {
        return Err(ArrError::not_found(format!(
            "Quality profile {id} not found in scope"
        )));
    }
    // Preserve the profile's existing media_type, per-tier MB/min overrides, and omitted
    // formatItems so updating via `/radarr/api/v3/qualityprofile/{id}` does not silently wipe fields.
    let mut input = parse_quality_profile_input(&body, existing.media_type, Some(&existing))?;

    // Audit 11 P1-2: Protect Simple profiles from silent conversion to Advanced mode.
    if existing.mode == ProfileMode::Simple {
        if !input.format_scores.is_empty() && input.format_scores != existing.format_scores {
            return Err(ArrError::conflict(
                "Cannot assign Custom Format scores to a Simple quality profile via Arr v3; convert the profile to Advanced mode in Marquee first",
            ));
        }
        input.mode = ProfileMode::Simple;
        input.simple_config = existing.simple_config.clone();
        input.format_scores = existing.format_scores.clone();
    }

    let updated = runtime
        .quality
        .update_profile(QualityProfileId::new(id), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "quality_profile.updated",
            None,
            audit_ctx,
            Some(json!({
                "quality_profile_id": updated.id.as_i64(),
                "name": updated.name,
                "via": "arr_v3",
            })),
        )
        .await;
    let cfs = runtime.quality.list_custom_formats().await?;
    Ok(Json(profile_to_arr_json(&updated, &cfs)))
}

pub async fn delete_quality_profile(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireSystemSettings(principal): ArrRequireSystemSettings,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let lib_media_type = resolve_scope_library_media_type(&runtime, scope).await?;
    let existing = runtime
        .quality
        .get_profile(QualityProfileId::new(id))
        .await?;
    if !profile_matches_resolved_scope(scope, lib_media_type, existing.media_type) {
        return Err(ArrError::not_found(format!(
            "Quality profile {id} not found in scope"
        )));
    }
    runtime
        .quality
        .delete_profile(QualityProfileId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "quality_profile.deleted",
            None,
            audit_ctx,
            Some(json!({ "quality_profile_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_profile_parse_rejects_truncating_ids_and_clamps_scores() {
        let wrapped_id = (1_i64 << 32) + 1;
        let body = json!({
            "name": "Overflow Guard",
            "cutoff": wrapped_id,
            "items": [
                { "quality": { "id": wrapped_id }, "allowed": true, "items": [] },
                { "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }
            ],
            "formatItems": [
                { "format": 7, "score": 9_999_999_999_i64 }
            ]
        });
        let parsed = parse_quality_profile_input(&body, VirtualMediaType::Any, None).unwrap();
        assert_eq!(parsed.qualities.len(), 1);
        assert_eq!(parsed.qualities[0].name, "WEBDL-2160p");
        assert_eq!(parsed.cutoff_quality, "WEBDL-2160p");
        assert_eq!(parsed.format_scores.len(), 1);
        assert_eq!(
            parsed.format_scores.get(&CustomFormatId::new(7)),
            Some(&i32::MAX)
        );

        assert!(parse_quality_profile_input(&json!([]), VirtualMediaType::Any, None).is_err());
        assert!(
            parse_quality_profile_input(
                &json!({ "name": "Empty Items", "items": [] }),
                VirtualMediaType::Any,
                None
            )
            .is_err()
        );
        assert!(
            parse_quality_profile_input(
                &json!({
                    "name": "Bad Format Id",
                    "items": [{ "quality": { "id": 3, "name": "WEBDL-2160p" }, "allowed": true, "items": [] }],
                    "formatItems": [{ "format": 0, "score": 500 }]
                }),
                VirtualMediaType::Any,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn profile_to_arr_json_emits_effective_min_upgrade_increment_for_major_improvements() {
        let p = QualityProfileView {
            id: QualityProfileId::new(10),
            name: "Movies — 1080p".to_string(),
            default_label: None,
            media_type: VirtualMediaType::Movie,
            language: "any".to_string(),
            mode: ProfileMode::Simple,
            upgrade_allowed: true,
            cutoff_quality: "Bluray-1080p".to_string(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_increment: 1,
            qualities: marquee_domain::quality::default_all_tiers(true),
            format_scores: BTreeMap::new(),
            simple_config: Some(marquee_domain::quality::SimpleProfileConfig {
                enabled: true,
                preference_upgrade_mode: "major_improvements".to_string(),
                ..Default::default()
            }),
            source: "simple".to_string(),
            external_id: None,
            external_slug: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let arr = profile_to_arr_json(&p, &[]);
        assert_eq!(arr["minUpgradeFormatScore"], json!(100));
    }
}
