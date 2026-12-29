//! Arr v3 Radarr `/collection` compatibility handlers (list, detail, update, bulk update).
//!
//! Owns projecting `CollectionSummary` / `CollectionDetail` into Radarr v5 collection DTOs
//! (including `movies[]`, `rootFolderPath`, `tags`, and subpath-aware `images[]`). Does *not*
//! own collection sync jobs or catalog persistence (`marquee-core::catalog`).
//! Invariant: enforces `ArrScope` movie-library isolation and `library.view`/`library.manage` RBAC.

use std::collections::HashMap;

use marquee_core::CollectionPartView;
use marquee_domain::MediaType;

use super::*;
use crate::media::{
    MediaCoverCtx, arr_collection_images_json, arr_lookup_images_json, format_arr_utc_datetime,
    load_mediacover_ctx, resolve_exact_scoped_root_folder, root_folder_path_map,
};
use crate::{
    ArrAuditContext, ArrRequireLibraryManage, ArrRequireLibraryView, ArrScope,
    parse_strict_positive_i64_array,
};

const MAX_BULK_COLLECTION_IDS: usize = 200;

fn min_availability_to_arr(v: MinimumAvailability) -> &'static str {
    match v {
        MinimumAvailability::Announced => "announced",
        MinimumAvailability::InCinemas => "inCinemas",
        MinimumAvailability::Released => "released",
    }
}

fn parse_arr_min_availability(raw: &str) -> Option<MinimumAvailability> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "announced" => Some(MinimumAvailability::Announced),
        "incinemas" | "in_cinemas" => Some(MinimumAvailability::InCinemas),
        "released" => Some(MinimumAvailability::Released),
        _ => None,
    }
}

fn collection_movies_json(
    runtime: &AppRuntime,
    parts: &[CollectionPartView],
    cover_ctx: &MediaCoverCtx,
) -> Vec<Value> {
    parts
        .iter()
        .map(|p| {
            let images = arr_lookup_images_json(
                runtime,
                cover_ctx.scope,
                &cover_ctx.base_path,
                cover_ctx.cache_enabled,
                p.poster_url.as_deref(),
                None,
            );
            let mut obj = json!({
                "tmdbId": p.tmdb_movie_id,
                "title": p.title,
                "year": p.year.unwrap_or(0),
                "inLibrary": p.media_item_id.is_some(),
                "isExisting": p.media_item_id.is_some(),
                "isExcluded": p.excluded,
                "images": images,
            });
            if let Some(map) = obj.as_object_mut()
                && let Some(dt) = format_arr_utc_datetime(p.release_date.as_deref())
            {
                map.insert("releaseDate".to_string(), json!(dt));
            }
            obj
        })
        .collect()
}

fn collection_summary_to_arr_json(
    runtime: &AppRuntime,
    c: &CollectionSummary,
    parts: &[CollectionPartView],
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    let last_write = c.artwork_updated_at.unwrap_or(c.updated_at);
    let images = arr_collection_images_json(
        cover_ctx.scope,
        &cover_ctx.base_path,
        cover_ctx.cache_enabled,
        c.id.as_i64(),
        c.poster_url.as_deref(),
        c.backdrop_url.as_deref(),
        last_write,
    );
    let root_folder_path = c
        .root_folder_id
        .and_then(|rf| rf_map.get(&rf.as_i64()).cloned())
        .unwrap_or_default();
    json!({
        "id": c.id.as_i64(),
        "title": c.title,
        "sortTitle": c.title.to_ascii_lowercase(),
        "tmdbId": c.tmdb_id,
        "overview": c.overview.as_deref().unwrap_or(""),
        "monitored": c.monitored,
        "rootFolderPath": root_folder_path,
        "qualityProfileId": c.quality_profile_id.map(|id| id.as_i64()).unwrap_or(0),
        "searchOnAdd": c.search_on_add,
        "minimumAvailability": min_availability_to_arr(c.minimum_availability),
        "images": images,
        "missingMovies": c.missing_count,
        "tags": [],
        "movies": collection_movies_json(runtime, parts, cover_ctx),
    })
}

fn collection_detail_to_arr_json(
    runtime: &AppRuntime,
    c: &CollectionDetail,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    collection_summary_to_arr_json(runtime, &c.summary, &c.parts, rf_map, cover_ctx)
}

async fn ensure_collection_scope_movie(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<bool, ArrError> {
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(false);
    }
    if let ArrScope::Library(lib_id) = scope {
        let lib = runtime.libraries.get(lib_id).await?;
        if lib.media_type != MediaType::Movie {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scoped_rf_map(libs: Vec<marquee_core::LibraryView>, scope: ArrScope) -> HashMap<i64, String> {
    let filtered: Vec<_> = libs
        .into_iter()
        .filter(|l| scope.allows_library(l.id, l.media_type))
        .collect();
    root_folder_path_map(&filtered)
}

async fn parse_collection_update_input(
    runtime: &AppRuntime,
    scope: ArrScope,
    obj: &Map<String, Value>,
) -> Result<UpdateCollectionInput, ArrError> {
    let min_avail = match obj.get("minimumAvailability") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| {
                ArrError::bad_request("'minimumAvailability' must be a string")
            })?;
            Some(parse_arr_min_availability(raw).ok_or_else(|| {
                ArrError::bad_request(format!("Invalid 'minimumAvailability' value '{raw}'"))
            })?)
        }
    };
    let quality_profile_id = match obj.get("qualityProfileId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let pid = v.as_i64().ok_or_else(|| {
                ArrError::bad_request("'qualityProfileId' must be an integer")
            })?;
            if pid < 0 {
                return Err(ArrError::bad_request(
                    "'qualityProfileId' must be a non-negative integer",
                ));
            }
            Some((pid > 0).then(|| QualityProfileId::new(pid)))
        }
    };
    let mut library_id = match obj.get("libraryId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let lid = v
                .as_i64()
                .ok_or_else(|| ArrError::bad_request("'libraryId' must be an integer"))?;
            if lid < 0 {
                return Err(ArrError::bad_request(
                    "'libraryId' must be a non-negative integer",
                ));
            }
            if let ArrScope::Library(scoped_lib_id) = scope
                && lid != scoped_lib_id.as_i64()
            {
                return Err(ArrError::bad_request(
                    "Requested libraryId does not match this library-scoped Arr endpoint",
                ));
            }
            if lid > 0 {
                let lib = runtime.libraries.get(LibraryId::new(lid)).await?;
                if !scope.allows_library(lib.id, lib.media_type) || lib.media_type != MediaType::Movie {
                    return Err(ArrError::bad_request(
                        "Requested libraryId is outside this movie Arr scope",
                    ));
                }
            }
            Some((lid > 0).then(|| LibraryId::new(lid)))
        }
    };
    let mut root_folder_id = match obj.get("rootFolderId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let rfid = v
                .as_i64()
                .ok_or_else(|| ArrError::bad_request("'rootFolderId' must be an integer"))?;
            if rfid < 0 {
                return Err(ArrError::bad_request(
                    "'rootFolderId' must be a non-negative integer",
                ));
            }
            if rfid > 0 {
                let libs = runtime.libraries.list().await?;
                let matched_lib = libs.into_iter().find(|l| {
                    scope.allows_library(l.id, l.media_type)
                        && l.media_type == MediaType::Movie
                        && l.root_folders.iter().any(|rf| rf.id.as_i64() == rfid)
                });
                if matched_lib.is_none() {
                    return Err(ArrError::bad_request(format!(
                        "Root folder {rfid} does not exist in this movie Arr scope"
                    )));
                }
            }
            Some((rfid > 0).then(|| RootFolderId::new(rfid)))
        }
    };

    if let Some(rf_path) = obj
        .get("rootFolderPath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (resolved_lib, resolved_rf, _) =
            resolve_exact_scoped_root_folder(runtime, scope, MediaType::Movie, rf_path)
                .await?
                .ok_or_else(|| {
                    ArrError::bad_request(format!(
                        "Root folder '{rf_path}' does not exist in this Arr scope"
                    ))
                })?;
        library_id = Some(Some(resolved_lib));
        root_folder_id = Some(Some(resolved_rf));
    }

    Ok(UpdateCollectionInput {
        monitored: obj.get("monitored").and_then(Value::as_bool),
        library_id,
        root_folder_id,
        quality_profile_id,
        minimum_availability: min_avail,
        search_on_add: obj.get("searchOnAdd").and_then(Value::as_bool),
    })
}

pub async fn list_collections(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    query: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !ensure_collection_scope_movie(&runtime, scope).await? {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let tmdb_filter = query.get_i32("tmdbId").map(i64::from);
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let libs = runtime.libraries.list().await?;
    let rf_map = scoped_rf_map(libs, scope);
    let rows = runtime
        .catalog
        .list_collections_for_library(scope.library_id(), tmdb_filter)
        .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|c| collection_summary_to_arr_json(&runtime, c, &c.parts, &rf_map, &cover_ctx))
        .collect();
    Ok(Json(Value::Array(items)))
}

pub async fn get_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrRequireLibraryView(_principal): ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    if !ensure_collection_scope_movie(&runtime, scope).await? {
        return Err(ArrError::not_found(format!("Collection {id} not found")));
    }
    let cid = CollectionId::new(id);
    if let ArrScope::Library(lib_id) = scope
        && !runtime.catalog.collection_visible_in_library(cid, lib_id).await?
    {
        return Err(ArrError::not_found(format!("Collection {id} not found")));
    }
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let libs = runtime.libraries.list().await?;
    let rf_map = scoped_rf_map(libs, scope);
    let detail = runtime.catalog.get_collection(cid).await?;
    Ok(Json(collection_detail_to_arr_json(
        &runtime, &detail, &rf_map, &cover_ctx,
    )))
}

pub async fn update_collection(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if !ensure_collection_scope_movie(&runtime, scope).await? {
        return Err(ArrError::not_found(format!("Collection {id} not found")));
    }
    let cid = CollectionId::new(id);
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let input = parse_collection_update_input(&runtime, scope, obj).await?;
    let updated = runtime
        .catalog
        .update_collection_scoped(cid, scope.library_id(), input)
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "collection.updated",
            None,
            audit_ctx,
            Some(json!({ "collection_id": id, "via": "arr_v3" })),
        )
        .await;
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let libs = runtime.libraries.list().await?;
    let rf_map = scoped_rf_map(libs, scope);
    Ok(Json(collection_detail_to_arr_json(
        &runtime, &updated, &rf_map, &cover_ctx,
    )))
}

/// `PUT /collection` — Radarr bulk collection editor (`collectionIds` + fields).
pub async fn bulk_update_collections(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrAuditContext(audit_ctx): ArrAuditContext,
    ArrRequireLibraryManage(principal): ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if !ensure_collection_scope_movie(&runtime, scope).await? {
        return Err(ArrError::bad_request(
            "This Arr endpoint is not a Radarr/movie scope",
        ));
    }
    let obj = body
        .as_object()
        .ok_or_else(|| ArrError::bad_request("Expected JSON object"))?;
    let raw_ids = obj
        .get("collectionIds")
        .ok_or_else(|| ArrError::bad_request("collectionIds must be a non-empty array"))?;
    let ids = parse_strict_positive_i64_array(raw_ids, "collectionIds", MAX_BULK_COLLECTION_IDS)?;
    if ids.is_empty() {
        return Err(ArrError::bad_request(
            "collectionIds must be a non-empty array",
        ));
    }
    let template = parse_collection_update_input(&runtime, scope, obj).await?;
    let cids: Vec<CollectionId> = ids.iter().copied().map(CollectionId::new).collect();
    let updated_rows = runtime
        .catalog
        .bulk_update_collections(&cids, scope.library_id(), template)
        .await?;
    let cover_ctx = load_mediacover_ctx(&runtime, scope).await;
    let libs = runtime.libraries.list().await?;
    let rf_map = scoped_rf_map(libs, scope);
    let out: Vec<Value> = updated_rows
        .iter()
        .map(|updated| collection_detail_to_arr_json(&runtime, updated, &rf_map, &cover_ctx))
        .collect();
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "collection.bulk_updated",
            None,
            audit_ctx,
            Some(json!({ "collection_ids": ids, "via": "arr_v3" })),
        )
        .await;
    Ok(Json(Value::Array(out)))
}
