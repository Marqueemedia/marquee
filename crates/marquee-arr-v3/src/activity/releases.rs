//! Arr v3 `/release` interactive search and grab handlers.
//!
//! Owns translating Radarr/Sonarr `/release` GET/POST calls to `AcquisitionService` target search
//! and release grab entry points. Does *not* own indexer querying or ranking (`marquee-core`).
//! Invariant: enforces `scoped_library_id` access checks; zero direct SeaORM queries.

use std::sync::Arc;

use axum::extract::State;
use axum::Json;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, EvaluatedReleaseView, GrabReleaseRequest};
use marquee_domain::{DownloadProtocol, EpisodeId, IndexerId, VersionTargetId};

use crate::media::{arr_quality_payload, find_scoped_episode_target, load_scoped_target_and_item};
use crate::quality::indexer_flag_name_to_id;
use crate::{ArrError, ArrPrincipal, ArrQuery, ArrScopeExt};

fn evaluated_release_to_arr(r: &EvaluatedReleaseView, target_id: i64, is_movie: bool) -> Value {
    let flags_mask: i64 = r
        .flags
        .iter()
        .filter_map(|f| indexer_flag_name_to_id(f))
        .fold(0, |acc, bit| acc | bit);
    let age_hours = r.age_hours.unwrap_or(0.0);
    json!({
        "guid": r.guid,
        "quality": arr_quality_payload(Some(&r.quality)),
        "customFormats": r.matched_formats.iter().map(|f| json!({ "id": f.id, "name": f.name })).collect::<Vec<_>>(),
        "customFormatScore": r.custom_format_score,
        "qualityWeight": r.quality_rank.unwrap_or(0),
        "age": (age_hours / 24.0).floor().max(0.0) as i64,
        "ageHours": age_hours,
        "ageMinutes": age_hours * 60.0,
        "size": r.size_bytes.unwrap_or(0),
        "indexerId": r.indexer_id.as_i64(),
        "indexer": r.indexer_name,
        "title": r.title,
        "fullSeason": r.is_season_pack,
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
        (detail.summary.id, false, q.get_i32("seasonNumber"), None)
    } else {
        return Err(ArrError::bad_request(
            "GET /release requires movieId, episodeId, or seriesId",
        ));
    };

    let result = runtime
        .acquisition
        .search_target(target_id, season, episode, true)
        .await?;
    let out: Vec<Value> = result
        .releases
        .iter()
        .map(|r| evaluated_release_to_arr(r, target_id.as_i64(), is_movie))
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn grab_release(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.manage")?;

    let (target_id, is_movie, season, episode, explicit_ep_ids) = if let Some(mid) = body
        .get("movieId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        (detail.summary.id, true, None, None, Vec::new())
    } else if let Some(eid) = body
        .get("episodeId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _, sn, en) =
            find_scoped_episode_target(&runtime, scope, EpisodeId::new(eid))
                .await?
                .ok_or_else(|| ArrError::not_found(format!("Episode {eid} not found")))?;
        (
            detail.summary.id,
            false,
            Some(sn),
            Some(en),
            vec![EpisodeId::new(eid)],
        )
    } else if let Some(sid) = body
        .get("seriesId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        let (detail, _) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let sn = body
            .get("seasonNumber")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let ep_ids: Vec<EpisodeId> = body
            .get("episodeIds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_i64)
                    .filter(|v| *v > 0)
                    .map(EpisodeId::new)
                    .collect()
            })
            .unwrap_or_default();
        (detail.summary.id, false, sn, None, ep_ids)
    } else {
        return Err(ArrError::bad_request(
            "POST /release requires movieId, episodeId, or seriesId",
        ));
    };

    let indexer_id = body
        .get("indexerId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(IndexerId::new);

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
        let protocol = match body
            .get("protocol")
            .and_then(Value::as_str)
            .unwrap_or("torrent")
            .to_ascii_lowercase()
            .as_str()
        {
            "usenet" => DownloadProtocol::Usenet,
            _ => DownloadProtocol::Torrent,
        };
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: explicit_ep_ids,
            release_title: title.to_string(),
            download_url: download_url.to_string(),
            protocol,
            indexer_id,
            indexer_name: body
                .get("indexer")
                .and_then(Value::as_str)
                .map(str::to_string),
            download_client_id: None,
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
            published_at: None,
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
    } else {
        let guid = body
            .get("guid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArrError::bad_request("POST /release requires 'guid' (or 'downloadUrl' + 'title')")
            })?;
        let search = runtime
            .acquisition
            .search_target(target_id, season, episode, true)
            .await?;
        let matched = search
            .releases
            .into_iter()
            .find(|r| r.guid == guid && indexer_id.is_none_or(|iid| r.indexer_id == iid))
            .ok_or_else(|| ArrError::not_found(format!("Release '{guid}' not found")))?;
        let ep_ids = if explicit_ep_ids.is_empty() {
            matched.matched_episode_ids
        } else {
            explicit_ep_ids
        };
        GrabReleaseRequest {
            version_target_id: target_id,
            episode_ids: ep_ids,
            release_title: matched.title,
            download_url: matched.download_url,
            protocol: matched.protocol,
            indexer_id: Some(matched.indexer_id),
            indexer_name: Some(matched.indexer_name),
            download_client_id: None,
            quality: Some(matched.quality),
            custom_format_score: Some(matched.custom_format_score),
            size_bytes: matched.size_bytes.and_then(|s| i64::try_from(s).ok()),
            published_at: matched.published_at,
            info_hash: matched.info_hash,
            is_season_pack: matched.is_season_pack,
            bypass_delay: true,
            fallback_triggered: false,
        }
    };

    let tracked = runtime.acquisition.grab_release(grab_req).await?;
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
