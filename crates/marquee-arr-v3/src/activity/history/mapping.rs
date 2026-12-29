//! Arr v3 `/history` mapping, event-type parsing, and sorting helpers.
//!
//! Owns `flatten_arr_history_data`, `history_event_type_to_arr`, `parse_event_type_filters`,
//! `parse_since_datetime`, `format_history_records`, and `sort_history_records`.
//! Does *not* own Axum route handlers or paginated scanning (`history::mod`).
//! Invariant: pure DTO translation over `marquee-core` views; zero direct SeaORM queries.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde_json::{Map, Value, json};

use marquee_core::{ActivityHistoryView, AppRuntime};
use marquee_domain::parser::parse_release_name;
use marquee_domain::{ActivityEventType, MediaType};

use crate::media::{
    arr_languages_from_release_title, arr_quality_payload, format_single_episode_arr,
    load_mediacover_ctx, load_target_detail_and_item_map, movie_to_arr_json, series_to_arr_json,
};
use crate::quality::arr_custom_formats_for_title;
use crate::{ArrError, ArrQuery, ArrScope};

use super::super::{EmbedOptions, load_target_scope_map_for_ids};

pub(super) fn flatten_arr_history_data(h: &ActivityHistoryView) -> (Value, String) {
    let mut out = Map::new();
    let mut external_download_id: Option<String> = None;
    if let Value::Object(map) = &h.details {
        for (k, v) in map {
            let s = match v {
                Value::Null => continue,
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                other => other.to_string(),
            };
            if k == "external_id" && !s.is_empty() {
                external_download_id = Some(s.clone());
            }
            out.insert(k.clone(), Value::String(s));
        }
    }
    if let Some(ref idx) = h.indexer_name
        && !idx.is_empty()
    {
        out.entry("indexer".to_string())
            .or_insert_with(|| Value::String(idx.clone()));
    }
    if let Some(ref dc) = h.download_client_name
        && !dc.is_empty()
    {
        out.entry("downloadClient".to_string())
            .or_insert_with(|| Value::String(dc.clone()));
        out.entry("downloadClientName".to_string())
            .or_insert_with(|| Value::String(dc.clone()));
    }
    if let Some(proto) = h.protocol {
        out.entry("protocol".to_string())
            .or_insert_with(|| Value::String(proto.as_str().to_string()));
    }
    if let Some(sz) = out.get("size_bytes").cloned() {
        out.entry("size".to_string()).or_insert(sz);
    }
    if let Some(dest) = out
        .get("destination_path")
        .or_else(|| out.get("imported_path"))
        .cloned()
    {
        out.entry("importedPath".to_string()).or_insert(dest);
    }
    if let Some(src) = out
        .get("source_path")
        .or_else(|| out.get("dropped_path"))
        .cloned()
    {
        out.entry("droppedPath".to_string()).or_insert(src);
    }
    if let Some(err) = out.get("error").or_else(|| out.get("reason")).cloned() {
        out.entry("message".to_string()).or_insert(err);
    }
    if !out.contains_key("releaseGroup")
        && let Some(rg) = parse_release_name(&h.source_title).release_group
    {
        out.insert("releaseGroup".to_string(), Value::String(rg));
    }
    let download_id = external_download_id
        .or_else(|| h.tracked_download_id.map(|t| t.to_string()))
        .unwrap_or_default();
    (Value::Object(out), download_id)
}

pub(super) fn history_event_type_to_arr(
    event_type: ActivityEventType,
    is_movie: bool,
) -> &'static str {
    match event_type {
        ActivityEventType::Grabbed => "grabbed",
        ActivityEventType::Imported | ActivityEventType::Upgraded => "downloadFolderImported",
        ActivityEventType::Failed
        | ActivityEventType::ImportFailed
        | ActivityEventType::Blocklisted => "downloadFailed",
        ActivityEventType::Deleted => {
            if is_movie {
                "movieFileDeleted"
            } else {
                "episodeFileDeleted"
            }
        }
        ActivityEventType::Relocated => {
            if is_movie {
                "movieFileRenamed"
            } else {
                "episodeFileRenamed"
            }
        }
    }
}

pub(super) fn parse_event_type_filters(
    raw_values: &[String],
    is_movie_scope: Option<bool>,
) -> HashSet<ActivityEventType> {
    let mut set = HashSet::new();
    for raw in raw_values {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "grabbed" => {
                set.insert(ActivityEventType::Grabbed);
            }
            "2"
            | "3"
            | "downloadfolderimported"
            | "moviefolderimported"
            | "seriesfolderimported"
            | "imported"
            | "upgraded" => {
                set.insert(ActivityEventType::Imported);
                set.insert(ActivityEventType::Upgraded);
            }
            "4" | "downloadfailed" | "failed" | "import_failed" | "blocklisted" => {
                set.insert(ActivityEventType::Failed);
                set.insert(ActivityEventType::ImportFailed);
                set.insert(ActivityEventType::Blocklisted);
            }
            "5" => {
                if is_movie_scope != Some(true) {
                    set.insert(ActivityEventType::Deleted);
                }
            }
            "6" => match is_movie_scope {
                Some(true) => {
                    set.insert(ActivityEventType::Deleted);
                }
                Some(false) => {
                    set.insert(ActivityEventType::Relocated);
                }
                None => {
                    set.insert(ActivityEventType::Deleted);
                    set.insert(ActivityEventType::Relocated);
                }
            },
            "7" => {
                if is_movie_scope != Some(false) {
                    set.insert(ActivityEventType::Imported);
                    set.insert(ActivityEventType::Upgraded);
                }
            }
            "8" => {
                if is_movie_scope != Some(false) {
                    set.insert(ActivityEventType::Relocated);
                }
            }
            "moviefiledeleted" | "episodefiledeleted" | "deleted" => {
                set.insert(ActivityEventType::Deleted);
            }
            "moviefilerenamed" | "episodefilerenamed" | "relocated" => {
                set.insert(ActivityEventType::Relocated);
            }
            _ => {}
        }
    }
    set
}

pub(super) fn parse_since_datetime(raw: &str) -> Result<DateTime<Utc>, ArrError> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Utc));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc));
        }
    }
    if trimmed.len() == 10
        && let Ok(d) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && let Some(dt) = d.and_hms_opt(0, 0, 0)
    {
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc));
    }
    Err(ArrError::bad_request(format!(
        "Invalid 'date' parameter '{raw}'"
    )))
}

pub(super) async fn format_history_records(
    runtime: &AppRuntime,
    scope: ArrScope,
    items: Vec<ActivityHistoryView>,
    embed: EmbedOptions,
    allow_paths: bool,
    queried_episode_ids: Option<&HashSet<i64>>,
) -> Result<Vec<Value>, ArrError> {
    let fixed_scope_is_movie: Option<bool> = match scope {
        ArrScope::Radarr => Some(true),
        ArrScope::Sonarr => Some(false),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Some(lib.media_type == MediaType::Movie)
        }
        ArrScope::Unified => None,
    };
    let unified_target_map = if fixed_scope_is_movie.is_none() {
        let target_ids = items
            .iter()
            .filter(|h| h.episode_id.is_none())
            .filter_map(|h| h.version_target_id);
        load_target_scope_map_for_ids(runtime, target_ids).await?
    } else {
        HashMap::new()
    };
    let cover_ctx = load_mediacover_ctx(runtime, scope).await;
    let (detail_map, rf_map) = if embed.any() {
        let tids = items.iter().filter_map(|h| h.version_target_id);
        load_target_detail_and_item_map(runtime, tids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };

    Ok(items
        .into_iter()
        .map(|h| {
            let is_movie = match fixed_scope_is_movie {
                Some(v) => v,
                None => {
                    if h.episode_id.is_some() || !h.episode_ids.is_empty() {
                        false
                    } else if let Some(tid) = h.version_target_id
                        && let Some((_, mt)) = unified_target_map.get(&tid.as_i64())
                    {
                        *mt == MediaType::Movie
                    } else {
                        true
                    }
                }
            };
            let event_type = history_event_type_to_arr(h.event_type, is_movie);
            let tid_opt = h.version_target_id.map(|v| v.as_i64());
            let eid_opt = queried_episode_ids
                .and_then(|allow| {
                    h.episode_ids
                        .iter()
                        .find(|e| allow.contains(&e.as_i64()))
                        .copied()
                })
                .or(h.episode_id)
                .or_else(|| h.episode_ids.first().copied())
                .map(|e| e.as_i64());
            let (mut data_obj, download_id) = flatten_arr_history_data(&h);
            if !allow_paths
                && let Some(data_map) = data_obj.as_object_mut()
            {
                for path_key in [
                    "destination_path",
                    "imported_path",
                    "source_path",
                    "dropped_path",
                    "importedPath",
                    "droppedPath",
                ] {
                    data_map.remove(path_key);
                }
            }
            let mut obj = json!({
                "id": h.id.as_i64(),
                "sourceTitle": h.source_title,
                "languages": arr_languages_from_release_title(&h.source_title),
                "quality": arr_quality_payload(h.quality.as_deref()),
                "customFormats": arr_custom_formats_for_title(&h.source_title, cover_ctx.ruleset.as_deref()),
                "customFormatScore": h.custom_format_score.unwrap_or(0),
                "qualityCutoffNotMet": false,
                "date": h.created_at,
                "eventType": event_type,
                "downloadId": download_id,
                "data": data_obj,
            });
            if let Some(map) = obj.as_object_mut() {
                if is_movie {
                    map.insert("movieId".to_string(), json!(tid_opt.unwrap_or(0)));
                } else {
                    map.insert("seriesId".to_string(), json!(tid_opt.unwrap_or(0)));
                    map.insert("episodeId".to_string(), json!(eid_opt.unwrap_or(0)));
                }
                if let Some(tid) = tid_opt
                    && let Some((detail, item)) = detail_map.get(&tid)
                {
                    if is_movie && embed.include_movie {
                        map.insert(
                            "movie".to_string(),
                            movie_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    }
                    if !is_movie && embed.include_series {
                        map.insert(
                            "series".to_string(),
                            series_to_arr_json(detail, item, &rf_map, &cover_ctx),
                        );
                    }
                    if !is_movie
                        && embed.include_episode
                        && let Some(eid) = eid_opt
                        && let Some(ep) = format_single_episode_arr(
                            detail,
                            item,
                            eid,
                            embed.include_episode_file,
                            Some(&rf_map),
                            None,
                            cover_ctx.ruleset.as_deref(),
                        )
                    {
                        map.insert("episode".to_string(), ep);
                    }
                }
            }
            obj
        })
        .collect())
}

pub(super) fn sort_history_records(records: &mut [Value], q: &ArrQuery) {
    let key = q
        .sort_key()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if key.is_empty() {
        return;
    }
    let asc = matches!(
        q.sort_direction()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("ascending" | "asc")
    );
    records.sort_by(|a, b| {
        let ord = match key.as_str() {
            "date" => a
                .get("date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("date").and_then(Value::as_str).unwrap_or("")),
            "sourcetitle" => a
                .get("sourceTitle")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase()
                .cmp(
                    &b.get("sourceTitle")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                ),
            "eventtype" => a
                .get("eventType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("eventType").and_then(Value::as_str).unwrap_or("")),
            "downloadid" => a
                .get("downloadId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .cmp(b.get("downloadId").and_then(Value::as_str).unwrap_or("")),
            _ => std::cmp::Ordering::Equal,
        };
        if asc { ord } else { ord.reverse() }
    });
}
