//! Arr v3 `/blocklist` listing and single/bulk deletion handlers.
//!
//! Owns translating Radarr/Sonarr blocklist endpoints into `AcquisitionService` filtered queries
//! and batch deletions with library scoping. Does *not* own blocklist persistence (`marquee-core`).
//! Invariant: pure DTO compatibility layer; zero direct SeaORM queries; records audit entries.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, BlocklistEntryView, BlocklistFilter, BlocklistSortKey, PageRequest, SortDirection,
    TargetListFilter,
};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::{ScoreContext, resolve_quality_name};
use marquee_domain::{BlocklistId, DownloadProtocol, LibraryId, MediaItemId, MediaType, VersionTargetId};

use crate::media::{
    arr_languages_from_parsed, arr_quality_payload, list_targets_with_filter, load_mediacover_ctx,
    load_target_detail_and_item_map, movie_to_arr_json, series_to_arr_json,
};
use crate::quality::arr_custom_formats_for_parsed;
use crate::{
    ArrAuditContext, ArrError, ArrId, ArrPrincipal, ArrQuery, ArrRequireQueueManage, ArrScope,
    ArrScopeExt, resolve_scope_media_types,
};

use super::arr_page_response;
use super::queue::ArrQueueBulkDeleteBody;

async fn scope_blocklist_filter(
    runtime: &AppRuntime,
    scope: ArrScope,
    protocols: Option<Vec<DownloadProtocol>>,
) -> Result<BlocklistFilter, ArrError> {
    Ok(BlocklistFilter {
        media_item_id: None,
        library_id: scope.library_id(),
        media_types: resolve_scope_media_types(runtime, scope).await?,
        protocols,
        ..Default::default()
    })
}

async fn resolve_blocklist_targets(
    runtime: &AppRuntime,
    scope: ArrScope,
    entries: &[BlocklistEntryView],
) -> Result<HashMap<MediaItemId, Option<(i64, MediaType)>>, ArrError> {
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<LibraryId, MediaType> =
        libs.into_iter().map(|l| (l.id, l.media_type)).collect();
    let mut item_target_cache: HashMap<MediaItemId, Option<(i64, MediaType)>> = HashMap::new();
    for entry in entries {
        let Some(mid) = entry.media_item_id else {
            continue;
        };
        if item_target_cache.contains_key(&mid) {
            continue;
        }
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
    }
    Ok(item_target_cache)
}

fn blocklist_entry_to_arr(
    entry: &BlocklistEntryView,
    target_id: Option<i64>,
    media_type: Option<MediaType>,
    detail_map: &HashMap<i64, (marquee_core::VersionTargetDetail, marquee_core::MediaItemDetail)>,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &crate::media::MediaCoverCtx,
) -> Value {
    let (movie_id, series_id) = match media_type {
        Some(MediaType::Movie) => (target_id, None),
        Some(MediaType::Series | MediaType::Anime) => (None, target_id),
        None => (None, None),
    };
    let parsed = parse_release_name(&entry.release_title);
    let qname = resolve_quality_name(&parsed);
    let custom_formats = arr_custom_formats_for_parsed(
        &entry.release_title,
        &parsed,
        &ScoreContext::default(),
        cover_ctx.ruleset.as_deref(),
    );
    let mut obj = json!({
        "id": entry.id.as_i64(),
        "movieId": movie_id,
        "seriesId": series_id,
        "episodeIds": entry.episode_ids.iter().map(|e| e.as_i64()).collect::<Vec<_>>(),
        "sourceTitle": entry.release_title,
        "languages": arr_languages_from_parsed(&parsed),
        "quality": arr_quality_payload(Some(&qname)),
        "customFormats": custom_formats,
        "date": entry.created_at,
        "protocol": entry.protocol.as_str(),
        "indexer": entry.indexer_name.clone().unwrap_or_default(),
        "message": entry.reason,
        "downloadId": entry.download_id,
    });
    if let Some(map) = obj.as_object_mut()
        && let Some(tid) = target_id
        && let Some((detail, item)) = detail_map.get(&tid)
    {
        if movie_id.is_some() {
            map.insert(
                "movie".to_string(),
                movie_to_arr_json(detail, item, rf_map, cover_ctx),
            );
        } else if series_id.is_some() {
            map.insert(
                "series".to_string(),
                series_to_arr_json(detail, item, rf_map, cover_ctx),
            );
        }
    }
    obj
}

async fn is_blocklist_entry_visible(
    runtime: &AppRuntime,
    scope: ArrScope,
    media_item_id: Option<MediaItemId>,
    lib_media_types: &HashMap<LibraryId, MediaType>,
    cache: &mut HashMap<MediaItemId, bool>,
) -> Result<bool, ArrError> {
    if scope == ArrScope::Unified {
        return Ok(true);
    }
    let Some(mid) = media_item_id else {
        return Ok(false);
    };
    if let Some(&cached) = cache.get(&mid) {
        return Ok(cached);
    }
    let visible = if scope.library_id().is_none() {
        // Radarr / Sonarr scopes match list_blocklist SQL on media_items.media_type directly,
        // so orphaned media items with 0 version_targets remain deletable.
        match runtime.catalog.get_item(mid).await {
            Ok(item) => scope.allows_media_type(item.media_type),
            Err(marquee_core::CoreError::NotFound(_)) => false,
            Err(err) => return Err(err.into()),
        }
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
        summaries.into_iter().any(|s| {
            lib_media_types
                .get(&s.library_id)
                .is_some_and(|&mt| scope.allows_library(s.library_id, mt))
        })
    };
    cache.insert(mid, visible);
    Ok(visible)
}

fn parse_blocklist_sort(q: &ArrQuery) -> (BlocklistSortKey, SortDirection) {
    let sort_key = match q
        .sort_key()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("sourcetitle") => BlocklistSortKey::SourceTitle,
        Some("indexer") => BlocklistSortKey::Indexer,
        Some("protocol") => BlocklistSortKey::Protocol,
        _ => BlocklistSortKey::Date,
    };
    let sort_direction = match q
        .sort_direction()
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ascending" | "asc") => SortDirection::Asc,
        _ => SortDirection::Desc,
    };
    (sort_key, sort_direction)
}

pub async fn list_blocklist(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("queue.view")?;
    let can_view_library = principal.has_permission("library.view");
    let raw_protos: Vec<String> = q
        .get_strings("protocols")
        .into_iter()
        .chain(q.get_strings("protocol"))
        .collect();
    let proto_filters: Vec<DownloadProtocol> = raw_protos
        .iter()
        .filter_map(|p| match p.trim().to_ascii_lowercase().as_str() {
            "1" | "usenet" => Some(DownloadProtocol::Usenet),
            "2" | "torrent" => Some(DownloadProtocol::Torrent),
            _ => None,
        })
        .collect();
    let page_num = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    if !raw_protos.is_empty() && proto_filters.is_empty() {
        return Ok(Json(arr_page_response(
            &q,
            page_num,
            page_size,
            "date",
            "descending",
            0,
            Vec::new(),
        )));
    }
    let protocols = (!proto_filters.is_empty()).then_some(proto_filters);
    let (sort_key, sort_direction) = parse_blocklist_sort(&q);
    let mut filter = scope_blocklist_filter(&runtime, scope, protocols).await?;
    filter.sort_key = sort_key;
    filter.sort_direction = sort_direction;
    let page = runtime
        .acquisition
        .list_blocklist_filtered(
            filter,
            PageRequest {
                page: Some(page_num),
                page_size: Some(page_size),
            },
        )
        .await?;
    let target_map = resolve_blocklist_targets(&runtime, scope, &page.items).await?;
    let (detail_map, rf_map) = if can_view_library {
        let target_ids = target_map
            .values()
            .filter_map(|v| v.map(|(tid, _)| VersionTargetId::new(tid)));
        load_target_detail_and_item_map(&runtime, target_ids).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let records: Vec<Value> = page
        .items
        .iter()
        .map(|entry| {
            let (tid, mt) = entry
                .media_item_id
                .and_then(|mid| target_map.get(&mid).copied().flatten())
                .map_or((None, None), |(t, m)| (Some(t), Some(m)));
            blocklist_entry_to_arr(entry, tid, mt, &detail_map, &rf_map, &cover_ctx)
        })
        .collect();
    Ok(Json(arr_page_response(
        &q,
        page.page,
        page.page_size,
        "date",
        "descending",
        page.total,
        records,
    )))
}

pub async fn delete_blocklist_item(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let entry = runtime
        .acquisition
        .get_blocklist_entry(BlocklistId::new(id))
        .await?
        .ok_or_else(|| ArrError::not_found(format!("Blocklist item {id} not found")))?;
    if scope != ArrScope::Unified {
        let lib_media_types: HashMap<LibraryId, MediaType> = if scope.library_id().is_some() {
            runtime
                .libraries
                .list()
                .await?
                .into_iter()
                .map(|l| (l.id, l.media_type))
                .collect()
        } else {
            HashMap::new()
        };
        let mut cache = HashMap::new();
        if !is_blocklist_entry_visible(
            &runtime,
            scope,
            entry.media_item_id,
            &lib_media_types,
            &mut cache,
        )
        .await?
        {
            return Err(ArrError::not_found(format!("Blocklist item {id} not found")));
        }
    }
    runtime
        .acquisition
        .delete_blocklist_entry(BlocklistId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "downloads.blocklist_deleted",
            None,
            audit_ctx,
            Some(json!({ "id": id, "via": "arr_v3", "scope": scope.scope_tag() })),
        )
        .await;
    Ok(StatusCode::OK)
}

pub async fn delete_blocklist_bulk(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireQueueManage(principal): ArrRequireQueueManage,
    Json(body): Json<ArrQueueBulkDeleteBody>,
) -> Result<StatusCode, ArrError> {
    if body.ids.is_empty() {
        return Err(ArrError::bad_request("ids must not be empty"));
    }
    if body.ids.len() > 200 {
        return Err(ArrError::bad_request("ids cannot exceed 200 entries"));
    }
    if body.ids.iter().any(|&id| id <= 0) {
        return Err(ArrError::bad_request("ids entries must be positive integers"));
    }
    let mut seen = HashSet::with_capacity(body.ids.len());
    let unique_ids: Vec<BlocklistId> = body
        .ids
        .into_iter()
        .filter(|&id| seen.insert(id))
        .map(BlocklistId::new)
        .collect();

    let entries = runtime
        .acquisition
        .get_blocklist_entries_by_ids(&unique_ids)
        .await?;
    let entry_by_id: HashMap<i64, BlocklistEntryView> = entries
        .into_iter()
        .map(|e| (e.id.as_i64(), e))
        .collect();
    let lib_media_types: HashMap<LibraryId, MediaType> = if scope.library_id().is_some() {
        runtime
            .libraries
            .list()
            .await?
            .into_iter()
            .map(|l| (l.id, l.media_type))
            .collect()
    } else {
        HashMap::new()
    };
    let mut item_visible_cache: HashMap<MediaItemId, bool> = HashMap::new();
    for &bid in &unique_ids {
        let Some(entry) = entry_by_id.get(&bid.as_i64()) else {
            return Err(ArrError::not_found(format!(
                "Blocklist item {} not found",
                bid.as_i64()
            )));
        };
        if !is_blocklist_entry_visible(
            &runtime,
            scope,
            entry.media_item_id,
            &lib_media_types,
            &mut item_visible_cache,
        )
        .await?
        {
            return Err(ArrError::not_found(format!(
                "Blocklist item {} not found",
                bid.as_i64()
            )));
        }
    }

    let deleted = runtime
        .acquisition
        .delete_blocklist_entries(&unique_ids)
        .await?;
    if deleted > 0 {
        let _ = runtime
            .auth
            .record_audit(
                Some(principal.user_id),
                "downloads.blocklist_bulk_deleted",
                None,
                audit_ctx,
                Some(json!({ "deleted": deleted, "via": "arr_v3", "scope": scope.scope_tag() })),
            )
            .await;
    }
    Ok(StatusCode::OK)
}
