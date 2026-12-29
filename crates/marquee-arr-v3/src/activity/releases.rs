//! Arr v3 `/release` and `/release/push` interactive search, grab, and push handlers.
//!
//! Owns translating Radarr/Sonarr `/release` GET/POST and `/release/push` POST calls to
//! `AcquisitionService` target search, grab, and real-time push entry points. Does *not* own
//! indexer querying or ranking (`marquee-core`).
//! Invariant: enforces `scoped_library_id` access checks; zero direct SeaORM queries.

use std::collections::HashSet;
use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, EvaluatedReleaseView, GrabReleaseRequest, PushReleaseOutcome, PushReleaseRequest,
};
use marquee_domain::{
    DownloadClientId, DownloadProtocol, EpisodeId, IndexerId, MediaType, VersionTargetId,
};
use marquee_domain::parser::parse_release_name;

use super::scope_media_types;
use crate::media::{
    arr_languages_from_parsed, arr_languages_from_release_title, arr_quality_payload,
    find_scoped_episode_target, load_scoped_target_and_item,
};
use crate::quality::{format_matched_cfs_arr, indexer_flag_name_to_id};
use crate::{
    ArrAuditContext, ArrError, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScopeExt,
};

fn parse_strict_release_episode_ids(raw: Option<&Value>) -> Result<Option<Vec<EpisodeId>>, ArrError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let arr = val
        .as_array()
        .ok_or_else(|| ArrError::bad_request("episodeIds must be an array of positive integers"))?;
    if arr.len() > 500 {
        return Err(ArrError::bad_request(
            "episodeIds cannot exceed 500 entries",
        ));
    }
    let mut seen = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(id) = entry.as_i64().filter(|&v| v > 0) else {
            return Err(ArrError::bad_request(
                "episodeIds entries must be positive integers",
            ));
        };
        if seen.insert(id) {
            out.push(EpisodeId::new(id));
        }
    }
    Ok(Some(out))
}

fn evaluated_release_to_arr(r: &EvaluatedReleaseView, target_id: i64, is_movie: bool) -> Value {
    let flags_mask: i64 = r
        .flags
        .iter()
        .filter_map(|f| indexer_flag_name_to_id(f))
        .fold(0, |acc, bit| acc | bit);
    let age_hours = r.age_hours.unwrap_or(0.0);
    let parsed = parse_release_name(&r.title);
    json!({
        "guid": r.guid,
        "quality": arr_quality_payload(Some(&r.quality)),
        "languages": arr_languages_from_parsed(&parsed),
        "customFormats": format_matched_cfs_arr(&r.matched_formats),
        "customFormatScore": r.custom_format_score,
        "qualityWeight": r.quality_rank.unwrap_or(0),
        "age": (age_hours / 24.0).floor().max(0.0) as i64,
        "ageHours": age_hours,
        "ageMinutes": age_hours * 60.0,
        "size": r.size_bytes.unwrap_or(0),
        "indexerId": r.indexer_id.as_i64(),
        "indexer": r.indexer_name,
        "title": r.title,
        "releaseGroup": parsed.release_group,
        "releaseHash": r.info_hash,
        "infoHash": r.info_hash,
        "fullSeason": r.is_season_pack,
        "seasonNumber": parsed.season,
        "episodeNumbers": parsed.episodes,
        "absoluteEpisodeNumbers": parsed.absolute_episode.into_iter().collect::<Vec<_>>(),
        "downloadAllowed": true,
        "approved": r.accepted,
        "rejected": !r.accepted,
        "rejections": r.rejection_reasons,
        "publishDate": r.published_at,
        "downloadUrl": r.download_url_redacted,
        "infoUrl": r.info_url,
        "protocol": r.protocol.as_str(),
        "seeders": r.seeders,
        "leechers": r.leechers,
        "indexerFlags": flags_mask,
        "movieId": if is_movie { Some(target_id) } else { None },
        "seriesId": if !is_movie { Some(target_id) } else { None },
        "episodeIds": r.matched_episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
    })
}

pub async fn list_releases(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (target_id, is_movie, season, episode) = if let Some(mid) = q.get_i64("movieId") {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        (detail.summary.id, true, None, None)
    } else if let Some(eid) = q.get_i64("episodeId") {
        let (detail, _, sn, en) =
            find_scoped_episode_target(&runtime, scope, EpisodeId::new(eid))
                .await?
                .ok_or_else(|| ArrError::not_found(format!("Episode {eid} not found")))?;
        (detail.summary.id, false, Some(sn), Some(en))
    } else if let Some(sid) = q.get_i64("seriesId") {
        let (detail, _) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let season_num = q.get_i32("seasonNumber");
        if let Some(sn) = season_num
            && sn < 0
        {
            return Err(ArrError::bad_request("seasonNumber must be non-negative"));
        }
        (detail.summary.id, false, season_num, None)
    } else {
        return Err(ArrError::bad_request(
            "GET /release requires movieId, episodeId, or seriesId",
        ));
    };

    let result = runtime
        .acquisition
        .search_target_read_only(target_id, season, episode, true)
        .await?;
    let out: Vec<Value> = result
        .releases
        .iter()
        .map(|r| evaluated_release_to_arr(r, target_id.as_i64(), is_movie))
        .collect();
    Ok(Json(Value::Array(out)))
}

fn parse_optional_positive_id(raw: Option<&Value>, field: &str) -> Result<Option<i64>, ArrError> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let Some(n) = v.as_i64() else {
                return Err(ArrError::bad_request(format!(
                    "{field} must be a non-negative integer"
                )));
            };
            if n < 0 {
                return Err(ArrError::bad_request(format!(
                    "{field} must be a non-negative integer"
                )));
            }
            if n == 0 { Ok(None) } else { Ok(Some(n)) }
        }
    }
}

pub async fn grab_release(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let explicit_ep_ids = parse_strict_release_episode_ids(body.get("episodeIds"))?;

    let indexer_id = parse_optional_positive_id(body.get("indexerId"), "indexerId")?
        .map(IndexerId::new);
    let download_client_id =
        parse_optional_positive_id(body.get("downloadClientId"), "downloadClientId")?
            .map(DownloadClientId::new);

    let (target_id, is_movie, season, episode, resolved_ep_ids, cached_by_guid) =
        if let Some(mid) = body
            .get("movieId")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
        {
            if explicit_ep_ids.as_ref().is_some_and(|v| !v.is_empty()) {
                return Err(ArrError::bad_request(
                    "episodeIds must be empty for movie grabs",
                ));
            }
            let (detail, _) = load_scoped_target_and_item(
                &runtime,
                scope,
                VersionTargetId::new(mid),
                true,
                "Movie",
            )
            .await?;
            (detail.summary.id, true, None, None, None, None)
        } else if let Some(eid) = body
            .get("episodeId")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
        {
            let (detail, _, sn, en) =
                find_scoped_episode_target(&runtime, scope, EpisodeId::new(eid))
                    .await?
                    .ok_or_else(|| ArrError::not_found(format!("Episode {eid} not found")))?;
            let eps = match explicit_ep_ids {
                Some(ref list) if list.is_empty() => {
                    return Err(ArrError::bad_request(
                        "episodeIds cannot be empty when explicitly provided for a series grab",
                    ));
                }
                Some(list) => list,
                None => vec![EpisodeId::new(eid)],
            };
            (detail.summary.id, false, Some(sn), Some(en), Some(eps), None)
        } else if let Some(sid) = body
            .get("seriesId")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
        {
            if explicit_ep_ids.as_ref().is_some_and(Vec::is_empty) {
                return Err(ArrError::bad_request(
                    "episodeIds cannot be empty when explicitly provided for a series grab",
                ));
            }
            let (detail, _) = load_scoped_target_and_item(
                &runtime,
                scope,
                VersionTargetId::new(sid),
                false,
                "Series",
            )
            .await?;
            let sn = match body.get("seasonNumber") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let parsed = v
                        .as_i64()
                        .and_then(|n| i32::try_from(n).ok())
                        .filter(|&n| n >= 0)
                        .ok_or_else(|| {
                            ArrError::bad_request("seasonNumber must be a non-negative integer")
                        })?;
                    Some(parsed)
                }
            };
            (detail.summary.id, false, sn, None, explicit_ep_ids, None)
        } else {
            // Standard Arr interactive-search grab sends only { guid, indexerId }.
            let guid = body
                .get("guid")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ArrError::bad_request(
                        "POST /release requires movieId, episodeId, seriesId, or a recently searched guid",
                    )
                })?;
            let cached = runtime
                .acquisition
                .lookup_cached_release_by_guid(indexer_id, guid)
                .await
                .ok_or_else(|| {
                    ArrError::bad_request(
                        "Release guid was not found in the recent search cache; re-run search or include movieId/seriesId/episodeId",
                    )
                })?;
            if cached.is_movie && explicit_ep_ids.as_ref().is_some_and(|v| !v.is_empty()) {
                return Err(ArrError::bad_request(
                    "episodeIds must be empty for movie grabs",
                ));
            }
            if !cached.is_movie && explicit_ep_ids.as_ref().is_some_and(Vec::is_empty) {
                return Err(ArrError::bad_request(
                    "episodeIds cannot be empty when explicitly provided for a series grab",
                ));
            }
            let label = if cached.is_movie { "Movie" } else { "Series" };
            let (detail, _) = load_scoped_target_and_item(
                &runtime,
                scope,
                cached.version_target_id,
                cached.is_movie,
                label,
            )
            .await?;
            let ep_ids = explicit_ep_ids.unwrap_or_else(|| cached.episode_ids.clone());
            (
                detail.summary.id,
                cached.is_movie,
                None,
                None,
                Some(ep_ids),
                Some(cached),
            )
        };

    let grab_req = if let (Some(download_url), Some(title)) = (
        body.get("downloadUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        body.get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        let protocol = match body.get("protocol") {
            None | Some(Value::Null) => DownloadProtocol::Torrent,
            Some(v) => {
                let raw = v.as_str().map(str::trim).ok_or_else(|| {
                    ArrError::bad_request(
                        "Invalid protocol; expected 'torrent' or 'usenet'",
                    )
                })?;
                if raw.is_empty() || raw.eq_ignore_ascii_case("torrent") {
                    DownloadProtocol::Torrent
                } else if raw.eq_ignore_ascii_case("usenet") {
                    DownloadProtocol::Usenet
                } else {
                    return Err(ArrError::bad_request(format!(
                        "Invalid protocol '{raw}'; expected 'torrent' or 'usenet'"
                    )));
                }
            }
        };
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: resolved_ep_ids.unwrap_or_default(),
            release_title: title.to_string(),
            download_url: download_url.to_string(),
            protocol,
            indexer_id,
            indexer_name: body
                .get("indexer")
                .and_then(Value::as_str)
                .map(str::to_string),
            download_client_id,
            quality: body
                .get("quality")
                .and_then(|q| q.get("quality"))
                .and_then(|q| q.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string),
            custom_format_score: body
                .get("customFormatScore")
                .and_then(Value::as_i64)
                .and_then(|v| i32::try_from(v).ok()),
            size_bytes: body.get("size").and_then(Value::as_i64),
            published_at: body
                .get("publishDate")
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
                .map(|dt| dt.with_timezone(&Utc)),
            info_hash: body
                .get("infoHash")
                .and_then(Value::as_str)
                .map(str::to_string),
            is_season_pack: body
                .get("fullSeason")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            bypass_delay: true,
            fallback_triggered: false,
        }
    } else if let Some(cached) = cached_by_guid {
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: resolved_ep_ids.unwrap_or(cached.episode_ids),
            release_title: cached.title,
            download_url: cached.download_url_redacted,
            protocol: cached.protocol,
            indexer_id: Some(cached.indexer_id),
            indexer_name: Some(cached.indexer_name),
            download_client_id,
            quality: Some(cached.quality),
            custom_format_score: Some(cached.custom_format_score),
            size_bytes: cached.size_bytes,
            published_at: cached.published_at,
            info_hash: cached.info_hash,
            is_season_pack: cached.is_season_pack,
            bypass_delay: true,
            fallback_triggered: false,
        }
    } else {
        let guid = body
            .get("guid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArrError::bad_request("POST /release requires 'guid' (or 'downloadUrl' + 'title')")
            })?;
        if let Some(cached) = runtime
            .acquisition
            .lookup_cached_release_by_guid(indexer_id, guid)
            .await
            .filter(|c| c.version_target_id == target_id)
        {
            GrabReleaseRequest {
                version_target_id: target_id,
                episode_ids: resolved_ep_ids.unwrap_or(cached.episode_ids),
                release_title: cached.title,
                download_url: cached.download_url_redacted,
                protocol: cached.protocol,
                indexer_id: Some(cached.indexer_id),
                indexer_name: Some(cached.indexer_name),
                download_client_id,
                quality: Some(cached.quality),
                custom_format_score: Some(cached.custom_format_score),
                size_bytes: cached.size_bytes,
                published_at: cached.published_at,
                info_hash: cached.info_hash,
                is_season_pack: cached.is_season_pack,
                bypass_delay: true,
                fallback_triggered: false,
            }
        } else {
            let search = runtime
                .acquisition
                .search_target(target_id, season, episode, true)
                .await?;
            let matched = search
                .releases
                .into_iter()
                .find(|r| r.guid == guid && indexer_id.is_none_or(|iid| r.indexer_id == iid))
                .ok_or_else(|| ArrError::not_found(format!("Release '{guid}' not found")))?;
            let ep_ids = resolved_ep_ids.unwrap_or(matched.matched_episode_ids);
            GrabReleaseRequest {
                version_target_id: target_id,
                episode_ids: ep_ids,
                release_title: matched.title,
                download_url: matched.download_url,
                protocol: matched.protocol,
                indexer_id: Some(matched.indexer_id),
                indexer_name: Some(matched.indexer_name),
                download_client_id,
                quality: Some(matched.quality),
                custom_format_score: Some(matched.custom_format_score),
                size_bytes: matched.size_bytes.and_then(|s| i64::try_from(s).ok()),
                published_at: matched.published_at,
                info_hash: matched.info_hash,
                is_season_pack: matched.is_season_pack,
                bypass_delay: true,
                fallback_triggered: false,
            }
        }
    };

    let tracked = runtime.acquisition.grab_release(grab_req).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "downloads.release_grabbed",
            None,
            audit_ctx,
            Some(json!({
                "tracked_download_id": tracked.id.as_i64(),
                "version_target_id": target_id.as_i64(),
                "protocol": tracked.protocol.as_str(),
                "indexer_id": tracked.indexer_id.map(|i| i.as_i64()),
                "via": "arr_v3",
                "scope": scope.scope_tag(),
            })),
        )
        .await;
    Ok(Json(json!({
        "guid": body.get("guid").and_then(Value::as_str).unwrap_or_default(),
        "title": tracked.release_title,
        "indexerId": tracked.indexer_id.map(|i| i.as_i64()).unwrap_or(0),
        "indexer": tracked.indexer_name.unwrap_or_default(),
        "protocol": tracked.protocol.as_str(),
        "approved": true,
        "rejected": false,
        "movieId": if is_movie { Some(target_id.as_i64()) } else { None },
        "seriesId": if !is_movie { Some(target_id.as_i64()) } else { None },
        "episodeIds": tracked.episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
    })))
}

fn push_outcome_to_arr(o: &PushReleaseOutcome) -> Value {
    let flags_mask: i64 = o
        .flags
        .iter()
        .filter_map(|f| indexer_flag_name_to_id(f))
        .fold(0, |acc, bit| acc | bit);
    let age_hours = o.age_hours.unwrap_or(0.0);
    let movie_id = match (o.media_type, o.version_target_id) {
        (Some(MediaType::Movie), Some(tid)) => Some(tid.as_i64()),
        _ => None,
    };
    let series_id = match (o.media_type, o.version_target_id) {
        (Some(MediaType::Series | MediaType::Anime), Some(tid)) => Some(tid.as_i64()),
        _ => None,
    };
    json!({
        "guid": o.guid,
        "quality": arr_quality_payload(Some(&o.quality)),
        "languages": arr_languages_from_release_title(&o.title),
        "customFormats": format_matched_cfs_arr(&o.matched_formats),
        "customFormatScore": o.custom_format_score,
        "qualityWeight": o.quality_rank.unwrap_or(0),
        "age": (age_hours / 24.0).floor().max(0.0) as i64,
        "ageHours": age_hours,
        "ageMinutes": age_hours * 60.0,
        "size": o.size_bytes.unwrap_or(0),
        "indexerId": o.indexer_id.map(|i| i.as_i64()).unwrap_or(0),
        "indexer": o.indexer_name,
        "title": o.title,
        "fullSeason": o.is_season_pack,
        "approved": o.approved,
        "rejected": o.rejected,
        "rejections": o.rejections,
        "publishDate": o.published_at,
        "downloadUrl": o.download_url_redacted,
        "infoUrl": o.info_url,
        "protocol": o.protocol.as_str(),
        "seeders": o.seeders,
        "leechers": o.leechers,
        "indexerFlags": flags_mask,
        "movieId": movie_id,
        "seriesId": series_id,
        "episodeIds": o.matched_episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
    })
}

fn parse_push_protocol(val: Option<&Value>) -> Result<DownloadProtocol, ArrError> {
    let raw = val
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ArrError::bad_request(
                "POST /release/push requires 'protocol' ('torrent' or 'usenet')",
            )
        })?;
    if raw.eq_ignore_ascii_case("torrent") {
        Ok(DownloadProtocol::Torrent)
    } else if raw.eq_ignore_ascii_case("usenet") {
        Ok(DownloadProtocol::Usenet)
    } else {
        Err(ArrError::bad_request(format!(
            "Invalid protocol '{raw}'; expected 'torrent' or 'usenet'"
        )))
    }
}

fn parse_push_indexer_flags(val: Option<&Value>) -> Option<u32> {
    let v = val?;
    if let Some(n) = v.as_u64() {
        return u32::try_from(n).ok();
    }
    if let Some(arr) = v.as_array() {
        let mask: i64 = arr
            .iter()
            .filter_map(Value::as_str)
            .filter_map(indexer_flag_name_to_id)
            .fold(0, |acc, bit| acc | bit);
        return u32::try_from(mask).ok();
    }
    None
}

pub async fn push_release(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {

    let Some(obj) = body.as_object() else {
        return Err(ArrError::bad_request(
            "POST /release/push body must be a JSON object",
        ));
    };

    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("POST /release/push requires non-empty 'title'"))?
        .to_string();

    let download_url = obj
        .get("downloadUrl")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ArrError::bad_request("POST /release/push requires non-empty 'downloadUrl'")
        })?
        .to_string();

    let protocol = parse_push_protocol(obj.get("protocol"))?;

    let publish_date = match obj.get("publishDate") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_str()
                .map(str::trim)
                .ok_or_else(|| ArrError::bad_request("publishDate must be an ISO-8601 string"))?;
            if raw.is_empty() {
                None
            } else {
                let parsed = DateTime::parse_from_rfc3339(raw).map_err(|_| {
                    ArrError::bad_request(
                        "Invalid publishDate; expected RFC 3339 / ISO-8601 timestamp",
                    )
                })?;
                Some(parsed.with_timezone(&Utc))
            }
        }
    };

    let opt_str = |key: &str| -> Option<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let opt_pos_i64 = |key: &str| -> Option<i64> {
        obj.get(key).and_then(Value::as_i64).filter(|&v| v > 0)
    };
    let parse_optional_zeroable_pos_id = |key: &str| -> Result<Option<i64>, ArrError> {
        match obj.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let id = v.as_i64().ok_or_else(|| {
                    ArrError::bad_request(format!("Invalid '{key}': expected integer"))
                })?;
                if id < 0 {
                    return Err(ArrError::bad_request(format!(
                        "Invalid '{key}': must be a non-negative integer"
                    )));
                }
                Ok((id > 0).then_some(id))
            }
        }
    };
    let indexer_id = parse_optional_zeroable_pos_id("indexerId")?.map(IndexerId::new);
    let download_client_id =
        parse_optional_zeroable_pos_id("downloadClientId")?.map(DownloadClientId::new);
    let opt_i32 = |key: &str| -> Option<i32> {
        obj.get(key)
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
    };

    let req = PushReleaseRequest {
        title,
        download_url,
        protocol,
        publish_date,
        guid: opt_str("guid"),
        info_hash: opt_str("infoHash"),
        size_bytes: obj.get("size").and_then(Value::as_i64).filter(|&s| s >= 0),
        indexer: opt_str("indexer"),
        indexer_id,
        download_client_id,
        info_url: opt_str("infoUrl"),
        magnet_url: opt_str("magnetUrl"),
        seeders: opt_i32("seeders"),
        leechers: opt_i32("leechers"),
        indexer_flags: parse_push_indexer_flags(obj.get("indexerFlags")),
        imdb_id: opt_str("imdbId"),
        tmdb_id: opt_pos_i64("tmdbId"),
        tvdb_id: opt_pos_i64("tvdbId"),
        media_type_filter: scope_media_types(scope),
        library_id_filter: scope.library_id(),
    };

    let outcomes = runtime.acquisition.evaluate_and_push_release(req).await?;
    let grabbed_count = outcomes.iter().filter(|o| o.grabbed).count();
    let delayed_count = outcomes.iter().filter(|o| o.delayed).count();
    if grabbed_count > 0 || delayed_count > 0 {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "downloads.release_pushed",
                None,
                audit_ctx,
                Some(json!({
                    "grabbed": grabbed_count,
                    "delayed": delayed_count,
                    "via": "arr_v3",
                    "scope": scope.scope_tag(),
                })),
            )
            .await;
    }
    let payload: Vec<Value> = outcomes.iter().map(push_outcome_to_arr).collect();
    Ok(Json(Value::Array(payload)))
}
