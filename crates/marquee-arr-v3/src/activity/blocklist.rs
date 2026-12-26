//! Arr v3 `/blocklist` listing and single/bulk deletion handlers.
//!
//! Owns translating Radarr/Sonarr blocklist endpoints into `AcquisitionService` blocklist calls
//! with library scoping. Does *not* own blocklist persistence (`marquee-core`).
//! Invariant: pure DTO compatibility layer; zero direct SeaORM queries.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde_json::{Value, json};

use marquee_core::{AppRuntime, BlocklistEntryView, PageRequest, TargetListFilter};
use marquee_domain::{BlocklistId, DownloadProtocol, LibraryId, MediaItemId, MediaType};

use crate::media::{arr_quality_payload, list_targets_with_filter};
use crate::{
    ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope, ArrScopeExt,
};

use super::arr_page_response;
use super::queue::ArrQueueBulkDeleteBody;

const MAX_BLOCKLIST_SCAN_PAGES: u64 = 20;

pub(super) async fn load_scoped_blocklist_entries(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<(BlocklistEntryView, Option<i64>, Option<MediaType>)>, ArrError> {
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<LibraryId, MediaType> =
        libs.into_iter().map(|l| (l.id, l.media_type)).collect();

    let mut all_entries = Vec::new();
    for page_num in 1..=MAX_BLOCKLIST_SCAN_PAGES {
        let page = runtime
            .acquisition
            .list_blocklist(
                None,
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
            )
            .await?;
        all_entries.extend(page.items);
        if !page.has_more {
            break;
        }
    }

    let mut item_target_cache: HashMap<MediaItemId, Option<(i64, MediaType)>> = HashMap::new();
    let mut out = Vec::new();

    for entry in all_entries {
        if let Some(mid) = entry.media_item_id {
            let resolved = if let Some(cached) = item_target_cache.get(&mid) {
                *cached
            } else {
                let summaries = list_targets_with_filter(
                    runtime,
                    TargetListFilter {
                        library_id: scope.library_id(),
                        media_item_id: Some(mid),
                        ..Default::default()
                    },
                )
                .await?;
                let matched = summaries.into_iter().find_map(|s| {
                    let mt = lib_media_types.get(&s.library_id).copied()?;
                    scope
                        .allows_library(s.library_id, mt)
                        .then_some((s.id.as_i64(), mt))
                });
                item_target_cache.insert(mid, matched);
                matched
            };
            match resolved {
                Some((tid, mt)) => out.push((entry, Some(tid), Some(mt))),
                None if scope == ArrScope::Unified => out.push((entry, None, None)),
                None => {}
            }
        } else if scope == ArrScope::Unified {
            out.push((entry, None, None));
        }
    }
    Ok(out)
}

fn blocklist_entry_to_arr(
    entry: &BlocklistEntryView,
    target_id: Option<i64>,
    media_type: Option<MediaType>,
) -> Value {
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    json!({
        "id": entry.id.as_i64(),
        "movieId": movie_id,
        "seriesId": series_id,
        "episodeIds": [],
        "sourceTitle": entry.release_title,
        "languages": [{ "id": 1, "name": "English" }],
        "quality": arr_quality_payload(None),
        "customFormats": [],
        "date": entry.created_at,
        "protocol": entry.protocol.as_str(),
        "indexer": entry.indexer_name.clone().unwrap_or_default(),
        "message": entry.reason,
        "downloadId": entry.download_id,
    })
}

pub async fn list_blocklist(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let proto_filters: HashSet<DownloadProtocol> = q
        .get_strings("protocols")
        .into_iter()
        .chain(q.get_strings("protocol"))
        .filter_map(|p| match p.to_ascii_lowercase().as_str() {
            "1" | "usenet" => Some(DownloadProtocol::Usenet),
            "2" | "torrent" => Some(DownloadProtocol::Torrent),
            _ => None,
        })
        .collect();

    let mut scoped = load_scoped_blocklist_entries(&runtime, scope).await?;
    if !proto_filters.is_empty() {
        scoped.retain(|(e, _, _)| proto_filters.contains(&e.protocol));
    }
    let total = scoped.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let records: Vec<Value> = scoped
        .into_iter()
        .skip(offset)
        .take(page_size as usize)
        .map(|(entry, tid, mt)| blocklist_entry_to_arr(&entry, tid, mt))
        .collect();
    Ok(Json(arr_page_response(
        &q,
        page,
        page_size,
        "date",
        "descending",
        total,
        records,
    )))
}

pub async fn delete_blocklist_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireQueueManage(_principal): ArrRequireQueueManage,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let entry = runtime
        .acquisition
        .get_blocklist_entry(BlocklistId::new(id))
        .await?
        .ok_or_else(|| ArrError::not_found(format!("Blocklist item {id} not found")))?;
    if scope != ArrScope::Unified {
        let Some(mid) = entry.media_item_id else {
            return Err(ArrError::not_found(format!("Blocklist item {id} not found")));
        };
        let libs = runtime.libraries.list().await?;
        let lib_media_types: HashMap<LibraryId, MediaType> =
            libs.into_iter().map(|l| (l.id, l.media_type)).collect();
        let summaries = list_targets_with_filter(
            &runtime,
            TargetListFilter {
                library_id: scope.library_id(),
                media_item_id: Some(mid),
                ..Default::default()
            },
        )
        .await?;
        let visible = summaries.into_iter().any(|s| {
            lib_media_types
                .get(&s.library_id)
                .is_some_and(|&mt| scope.allows_library(s.library_id, mt))
        });
        if !visible {
            return Err(ArrError::not_found(format!("Blocklist item {id} not found")));
        }
    }
    runtime
        .acquisition
        .delete_blocklist_entry(BlocklistId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

pub async fn delete_blocklist_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireQueueManage(_principal): ArrRequireQueueManage,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    let scoped = load_scoped_blocklist_entries(&runtime, scope).await?;
    let visible_ids: HashSet<i64> = scoped.iter().map(|(e, _, _)| e.id.as_i64()).collect();
    let mut seen = HashSet::with_capacity(body.ids.len());
    for id in body.ids {
        if seen.insert(id) && visible_ids.contains(&id) {
            runtime
                .acquisition
                .delete_blocklist_entry(BlocklistId::new(id))
                .await?;
        }
    }
    Ok(StatusCode::OK)
}
