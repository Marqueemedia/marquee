//! Queue DTO projection, status normalization, filtering, and sorting helpers for Arr v3 `/queue`.
//!
//! Owns `ScopedQueueRow`, `normalize_arr_queue_status`, `tracked_download_status_and_state`,
//! `queue_entry_to_arr`, `sort_scoped_queue_rows`, and `filter_rows_by_query`.
//! Does *not* own route handlers (`mod.rs`) or delayed-grab persistence/actions (`delayed.rs`).
//! Invariant: deterministic ID allocation separates tracked (`<1e9`), delayed (`1e9..1.5e9`),
//! and synthetic unmanaged (`1.5e9..2e9`) IDs cleanly below `i32::MAX`.

use std::collections::{HashMap, HashSet};

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use marquee_core::{PendingDelayedGrabView, QueueEntryView};
use marquee_domain::{DownloadState, MediaType, VersionTargetId};

use crate::ArrQuery;
use crate::media::{
    MediaCoverCtx, arr_languages_from_release_title, arr_quality_payload,
    format_single_episode_arr, movie_to_arr_json, series_to_arr_json,
};
use crate::quality::arr_custom_formats_for_title;

use super::super::EmbedOptions;
use super::delayed::SYNTHETIC_QUEUE_ID_BASE;

pub(super) enum ScopedQueueRow<'a> {
    Live(&'a QueueEntryView, Option<MediaType>),
    Delayed(&'a PendingDelayedGrabView, MediaType),
}

impl ScopedQueueRow<'_> {
    pub(super) fn version_target_id(&self) -> Option<VersionTargetId> {
        match self {
            Self::Live(e, _) => e.tracked_download.as_ref().and_then(|t| t.version_target_id),
            Self::Delayed(d, _) => Some(d.version_target_id),
        }
    }
}

pub(super) fn synthetic_queue_id(client_id: &str, external_id: &str) -> i64 {
    // Deterministic non-zero FNV-1a hash in [1_500_000_000, 1_999_999_999] so it never
    // collides with tracked_download IDs (<1e9), delayed grabs (1e9..1.5e9), or i32::MAX.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in client_id
        .as_bytes()
        .iter()
        .chain([&b':'])
        .chain(external_id.as_bytes())
    {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    SYNTHETIC_QUEUE_ID_BASE + (hash % 500_000_000) as i64
}

pub(super) fn format_timeleft(eta_seconds: Option<i64>) -> Option<String> {
    let secs = eta_seconds.filter(|&s| s >= 0)?;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hours = rem / 3600;
    let mins = (rem % 3600) / 60;
    let s = rem % 60;
    if days > 0 {
        Some(format!("{days}.{hours:02}:{mins:02}:{s:02}"))
    } else {
        Some(format!("{hours:02}:{mins:02}:{s:02}"))
    }
}

pub(super) fn normalize_arr_queue_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "seeding" | "completed" => "completed",
        "moving" | "verifying" | "checking" | "downloading_metadata" | "allocating"
        | "downloading" => "downloading",
        "stalled" | "queued" => "queued",
        "paused" => "paused",
        "warning" => "warning",
        "error" | "failed" => "failed",
        "delay" => "delay",
        _ => "downloading",
    }
}

pub(super) fn tracked_download_status_and_state(entry: &QueueEntryView) -> (&'static str, &'static str) {
    if let Some(td) = entry.tracked_download.as_ref() {
        let status = match td.state {
            DownloadState::NeedsManualImport => "warning",
            DownloadState::Failed => "error",
            _ => "ok",
        };
        let state = match td.state {
            DownloadState::Submitting | DownloadState::Queued | DownloadState::Downloading => {
                "downloading"
            }
            DownloadState::Relocating => "importPending",
            DownloadState::Importing => "importing",
            DownloadState::NeedsManualImport => "importBlocked",
            DownloadState::ImportedSeeding | DownloadState::Imported => "imported",
            DownloadState::Failed => "failed",
            DownloadState::Removed => "ignored",
        };
        (status, state)
    } else {
        let status = if entry.item.status.eq_ignore_ascii_case("failed")
            || entry.item.status.eq_ignore_ascii_case("error")
        {
            "error"
        } else if entry.item.is_stalled || entry.item.is_metadata_stalled {
            "warning"
        } else {
            "ok"
        };
        let state = if entry.item.status.eq_ignore_ascii_case("failed")
            || entry.item.status.eq_ignore_ascii_case("error")
        {
            "failed"
        } else if entry.item.status.eq_ignore_ascii_case("completed")
            || entry.item.status.eq_ignore_ascii_case("seeding")
        {
            "importPending"
        } else {
            "downloading"
        };
        (status, state)
    }
}

pub(super) fn queue_entry_to_arr(
    entry: &QueueEntryView,
    media_type: Option<MediaType>,
    embed: EmbedOptions,
    detail_map: &HashMap<i64, (marquee_core::VersionTargetDetail, marquee_core::MediaItemDetail)>,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    let td = entry.tracked_download.as_ref();
    let total = entry.item.size_bytes;
    let remaining = entry.item.remaining_bytes;
    let target_id = td.and_then(|t| t.version_target_id).map(|v| v.as_i64());
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    let episode_id = td.and_then(|t| t.episode_ids.first()).map(|e| e.as_i64());
    let (tracked_status, tracked_state) = tracked_download_status_and_state(entry);
    let id = td
        .map(|t| t.id.as_i64())
        .filter(|&v| v > 0)
        .unwrap_or_else(|| synthetic_queue_id(&entry.item.client_id, &entry.item.external_id));
    let timeleft = format_timeleft(entry.item.eta_seconds);
    let est_completion = entry
        .item
        .eta_seconds
        .filter(|&s| (0..8_640_000).contains(&s))
        .and_then(|s| Duration::try_seconds(s).and_then(|d| Utc::now().checked_add_signed(d)));
    let mut season_number: Option<i32> = None;
    let mut ep_has_file: Option<bool> = None;
    if let Some(tid) = target_id
        && let Some((detail, _)) = detail_map.get(&tid)
        && let Some(eid) = episode_id
        && let Some(tep) = detail
            .episodes
            .iter()
            .find(|e| e.episode_id.as_i64() == eid)
    {
        season_number = Some(tep.season_number);
        ep_has_file = Some(tep.has_file);
    }

    let mut obj = json!({
        "id": id,
        "title": entry.item.title,
        "size": total,
        "sizeleft": remaining,
        "timeleft": timeleft,
        "status": normalize_arr_queue_status(&entry.item.status),
        "trackedDownloadStatus": tracked_status,
        "trackedDownloadState": tracked_state,
        "statusMessages": td.and_then(|t| t.status_message.clone()).map(|m| vec![json!({ "title": m, "messages": [m] })]).unwrap_or_default(),
        "errorMessage": entry.item.error_message.clone().unwrap_or_default(),
        "downloadId": entry.item.external_id,
        "protocol": entry.item.protocol.as_str(),
        "downloadClient": entry.item.client_name,
        "downloadClientHasPostImportCategory": false,
        "indexer": td.and_then(|t| t.indexer_name.clone()).unwrap_or_default(),
        "outputPath": entry.item.mapped_output_path.clone().or_else(|| entry.item.remote_output_path.clone()).unwrap_or_default(),
        "quality": arr_quality_payload(td.and_then(|t| t.quality.as_deref())),
        "customFormats": arr_custom_formats_for_title(&entry.item.title, cover_ctx.ruleset.as_deref()),
        "customFormatScore": td.and_then(|t| t.custom_format_score).unwrap_or(0),
        "languages": arr_languages_from_release_title(&entry.item.title),
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(mid) = movie_id {
            map.insert("movieId".to_string(), json!(mid));
        }
        if let Some(sid) = series_id {
            map.insert("seriesId".to_string(), json!(sid));
        }
        if let Some(eid) = episode_id {
            map.insert("episodeId".to_string(), json!(eid));
        }
        if let Some(sn) = season_number {
            map.insert("seasonNumber".to_string(), json!(sn));
        }
        if let Some(hf) = ep_has_file {
            map.insert("episodeHasFile".to_string(), json!(hf));
        }
        if let Some(est) = est_completion {
            map.insert("estimatedCompletionTime".to_string(), json!(est));
        }
        if let Some(added) = td.map(|t| t.grabbed_at) {
            map.insert("added".to_string(), json!(added));
        }
        if let Some(tid) = target_id
            && let Some((detail, item)) = detail_map.get(&tid)
        {
            if movie_id.is_some() && embed.include_movie {
                map.insert(
                    "movie".to_string(),
                    movie_to_arr_json(detail, item, rf_map, cover_ctx),
                );
            }
            if series_id.is_some() && embed.include_series {
                map.insert(
                    "series".to_string(),
                    series_to_arr_json(detail, item, rf_map, cover_ctx),
                );
            }
            if series_id.is_some()
                && embed.include_episode
                && let Some(eid) = episode_id
                && let Some(ep) = format_single_episode_arr(
                    detail,
                    item,
                    eid,
                    embed.include_episode_file,
                    Some(rf_map),
                    Some(&HashSet::from([(tid, eid)])),
                    cover_ctx.ruleset.as_deref(),
                )
            {
                map.insert("episode".to_string(), ep);
            }
        }
    }
    obj
}

pub(super) fn sort_scoped_queue_rows(rows: &mut [ScopedQueueRow<'_>], q: &ArrQuery) {
    let key = q
        .sort_key()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if key.is_empty() {
        return;
    }
    let asc = !matches!(
        q.sort_direction()
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("descending" | "desc")
    );
    let now = Utc::now();
    rows.sort_by(|a, b| {
        let ord = match key.as_str() {
            "timeleft" => {
                let eta = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => {
                        e.item.eta_seconds.filter(|&s| s >= 0).unwrap_or(i64::MAX)
                    }
                    ScopedQueueRow::Delayed(d, _) => (d.grab_after_at - now).num_seconds().max(0),
                };
                eta(a).cmp(&eta(b))
            }
            "title" => {
                let t = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => e.item.title.to_ascii_lowercase(),
                    ScopedQueueRow::Delayed(d, _) => d.release_title.to_ascii_lowercase(),
                };
                t(a).cmp(&t(b))
            }
            "size" => {
                let sz = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => e.item.size_bytes,
                    ScopedQueueRow::Delayed(d, _) => d.size_bytes.unwrap_or(0).max(0) as u64,
                };
                sz(a).cmp(&sz(b))
            }
            "sizeleft" => {
                let rem = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => e.item.remaining_bytes,
                    ScopedQueueRow::Delayed(d, _) => d.size_bytes.unwrap_or(0).max(0) as u64,
                };
                rem(a).cmp(&rem(b))
            }
            "status" => {
                let st = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => normalize_arr_queue_status(&e.item.status),
                    ScopedQueueRow::Delayed(_, _) => "delay",
                };
                st(a).cmp(st(b))
            }
            "downloadclient" => {
                let dc = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => e.item.client_name.to_ascii_lowercase(),
                    ScopedQueueRow::Delayed(_, _) => String::new(),
                };
                dc(a).cmp(&dc(b))
            }
            "indexer" => {
                let idx = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => e
                        .tracked_download
                        .as_ref()
                        .and_then(|t| t.indexer_name.as_deref())
                        .unwrap_or("")
                        .to_ascii_lowercase(),
                    ScopedQueueRow::Delayed(d, _) => {
                        d.indexer_name.as_deref().unwrap_or("").to_ascii_lowercase()
                    }
                };
                idx(a).cmp(&idx(b))
            }
            "added" => {
                let added = |r: &ScopedQueueRow<'_>| match r {
                    ScopedQueueRow::Live(e, _) => {
                        e.tracked_download.as_ref().map(|t| t.grabbed_at)
                    }
                    ScopedQueueRow::Delayed(d, _) => Some(d.created_at),
                };
                added(a).cmp(&added(b))
            }
            _ => std::cmp::Ordering::Equal,
        };
        if asc { ord } else { ord.reverse() }
    });
}

pub(super) fn filter_rows_by_query(
    rows: &mut Vec<ScopedQueueRow<'_>>,
    movie_ids: &Option<HashSet<i64>>,
    series_ids: &Option<HashSet<i64>>,
    episode_ids: &Option<HashSet<i64>>,
    protocol_filter: &[String],
) {
    rows.retain(|row| {
        let (tid, mt, eps, proto) = match row {
            ScopedQueueRow::Live(e, mt) => (
                e.tracked_download
                    .as_ref()
                    .and_then(|t| t.version_target_id)
                    .map(|v| v.as_i64()),
                *mt,
                e.tracked_download
                    .as_ref()
                    .map(|t| t.episode_ids.as_slice())
                    .unwrap_or(&[]),
                e.item.protocol.as_str(),
            ),
            ScopedQueueRow::Delayed(d, mt) => (
                Some(d.version_target_id.as_i64()),
                Some(*mt),
                d.episode_ids.as_slice(),
                d.protocol.as_str(),
            ),
        };
        if let Some(allow) = movie_ids
            && !(mt == Some(MediaType::Movie) && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(allow) = series_ids
            && !(matches!(mt, Some(MediaType::Series | MediaType::Anime))
                && tid.is_some_and(|id| allow.contains(&id)))
        {
            return false;
        }
        if let Some(allow) = episode_ids
            && !eps.iter().any(|e| allow.contains(&e.as_i64()))
        {
            return false;
        }
        protocol_filter.is_empty()
            || protocol_filter.contains(&proto.to_ascii_lowercase())
    });
}
