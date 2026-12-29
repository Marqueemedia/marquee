//! Arr v3 `/exclusions` and `/importlistexclusion` compatibility handlers.
//!
//! Owns import-exclusion list/paged/get/create/delete handlers delegating strictly to
//! `TargetService::{list_import_exclusions_scoped, get_import_exclusion, add_import_exclusion,
//! remove_import_exclusion}`. Does *not* own exclusion storage or import-list sync scheduling.
//! Invariants: resolves `ArrScope` media types once per request (no N+1) and enforces pre-body
//! `ArrRequireLibraryManage` on mutations.

use super::*;

fn exclusion_to_arr_json(ex: &ImportExclusionView, is_sonarr: bool) -> Value {
    if is_sonarr {
        json!({
            "id": ex.id.as_i64(),
            "tvdbId": ex.tvdb_id.unwrap_or(0),
            "tmdbId": ex.tmdb_id.unwrap_or(0),
            "title": ex.title,
            "movieTitle": ex.title,
            "movieYear": ex.year.unwrap_or(0),
        })
    } else {
        json!({
            "id": ex.id.as_i64(),
            "tmdbId": ex.tmdb_id.unwrap_or(0),
            "tvdbId": ex.tvdb_id.unwrap_or(0),
            "movieTitle": ex.title,
            "movieYear": ex.year.unwrap_or(0),
            "title": ex.title,
        })
    }
}

fn scope_allows_media_type_list(mts: &Option<Vec<MediaType>>, mt: MediaType) -> bool {
    mts.as_ref().is_none_or(|allowed| allowed.contains(&mt))
}

pub async fn list_import_exclusions(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let allowed_mts = crate::resolve_scope_media_types(&runtime, scope).await?;
    let mut out = Vec::new();
    let mut page_num: u64 = 1;
    loop {
        let page = runtime
            .targets
            .list_import_exclusions_scoped(
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
                allowed_mts.as_deref(),
                Some("id"),
                true,
            )
            .await?;
        for ex in &page.items {
            out.push(exclusion_to_arr_json(ex, is_sonarr));
        }
        if !page.has_more || page_num >= 100 {
            break;
        }
        page_num += 1;
    }
    Ok(Json(Value::Array(out)))
}

pub async fn list_import_exclusions_paged(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    q: ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let allowed_mts = crate::resolve_scope_media_types(&runtime, scope).await?;
    let page_num = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let raw_sort = q.sort_key().unwrap_or_else(|| "id".to_string());
    let sort_key = match raw_sort.to_ascii_lowercase().as_str() {
        "title" | "movietitle" => "title",
        "year" | "movieyear" => "year",
        "tmdbid" | "tmdb_id" => "tmdb_id",
        "tvdbid" | "tvdb_id" => "tvdb_id",
        "createdat" | "created_at" => "created_at",
        _ => "id",
    };
    let sort_desc = q
        .sort_direction()
        .map(|d| !d.eq_ignore_ascii_case("ascending") && !d.eq_ignore_ascii_case("asc"))
        .unwrap_or(true);
    let page = runtime
        .targets
        .list_import_exclusions_scoped(
            PageRequest {
                page: Some(page_num),
                page_size: Some(page_size),
            },
            allowed_mts.as_deref(),
            Some(sort_key),
            sort_desc,
        )
        .await?;
    let records: Vec<Value> = page
        .items
        .iter()
        .map(|ex| exclusion_to_arr_json(ex, is_sonarr))
        .collect();
    Ok(Json(json!({
        "page": page_num,
        "pageSize": page_size,
        "sortKey": sort_key,
        "sortDirection": if sort_desc { "descending" } else { "ascending" },
        "totalRecords": page.total,
        "records": records,
    })))
}

pub async fn get_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrRequireLibraryManage(_principal): crate::ArrRequireLibraryManage,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let allowed_mts = crate::resolve_scope_media_types(&runtime, scope).await?;
    let found = runtime
        .targets
        .get_import_exclusion(ImportExclusionId::new(id))
        .await?
        .filter(|ex| scope_allows_media_type_list(&allowed_mts, ex.media_type))
        .ok_or_else(|| ArrError::not_found(format!("Import exclusion {id} not found")))?;
    Ok(Json(exclusion_to_arr_json(&found, is_sonarr)))
}

fn parse_optional_non_neg_i32(body: &Value, key: &str) -> Result<Option<i32>, ArrError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v
                .as_i64()
                .ok_or_else(|| ArrError::bad_request(format!("'{key}' must be an integer")))?;
            if raw < 0 {
                return Err(ArrError::bad_request(format!(
                    "'{key}' must be a non-negative integer"
                )));
            }
            if raw == 0 {
                return Ok(None);
            }
            let val = i32::try_from(raw)
                .map_err(|_| ArrError::bad_request(format!("'{key}' is out of range")))?;
            Ok(Some(val))
        }
    }
}

pub async fn create_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    crate::ArrRequireLibraryManage(principal): crate::ArrRequireLibraryManage,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request("Request body must be a JSON object"));
    }
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;

    let mut tmdb_id = parse_optional_non_neg_i32(&body, "tmdbId")?;
    let tvdb_id = parse_optional_non_neg_i32(&body, "tvdbId")?;

    let media_type = match scope {
        ArrScope::Radarr => MediaType::Movie,
        ArrScope::Sonarr => MediaType::Series,
        ArrScope::Unified => {
            if tmdb_id.is_none() && tvdb_id.is_some() {
                MediaType::Series
            } else {
                MediaType::Movie
            }
        }
        ArrScope::Library(lib_id) => runtime.libraries.get(lib_id).await?.media_type,
    };

    // Enrich `tmdb_id` from local catalog only when the matched item shares the same media_type.
    if tmdb_id.is_none()
        && let Some(tvdb) = tvdb_id
        && let Ok(Some(local)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb.to_string())
            .await
        && (local.media_type == media_type
            || (matches!(media_type, MediaType::Series | MediaType::Anime)
                && matches!(local.media_type, MediaType::Series | MediaType::Anime)))
    {
        tmdb_id = local
            .external_ids
            .iter()
            .find(|ext| {
                matches!(
                    ext.provider,
                    ExternalIdProvider::TmdbTv | ExternalIdProvider::TmdbMovie
                )
            })
            .and_then(|ext| ext.external_id.parse::<i32>().ok())
            .filter(|v| *v > 0);
    }

    if tmdb_id.is_none() && tvdb_id.is_none() {
        return Err(ArrError::bad_request(
            "Import exclusion requires a positive 'tmdbId' or 'tvdbId'",
        ));
    }

    let title = body
        .get("movieTitle")
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Excluded Media")
        .to_string();

    let year = body
        .get("movieYear")
        .or_else(|| body.get("year"))
        .and_then(Value::as_i64)
        .filter(|y| *y > 0)
        .and_then(|y| i32::try_from(y).ok());

    let saved = runtime
        .targets
        .add_import_exclusion(AddImportExclusionInput {
            media_type,
            tmdb_id,
            tvdb_id,
            title,
            year,
        })
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "import_exclusion.created",
            None,
            audit_ctx,
            Some(json!({
                "id": saved.id.as_i64(),
                "media_type": saved.media_type.as_str(),
                "tmdb_id": saved.tmdb_id,
                "tvdb_id": saved.tvdb_id,
                "via": "arr_v3",
            })),
        )
        .await;

    Ok((
        StatusCode::CREATED,
        Json(exclusion_to_arr_json(&saved, is_sonarr)),
    ))
}

pub async fn delete_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    crate::ArrRequireLibraryManage(principal): crate::ArrRequireLibraryManage,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    let allowed_mts = crate::resolve_scope_media_types(&runtime, scope).await?;
    let exists_in_scope = runtime
        .targets
        .get_import_exclusion(ImportExclusionId::new(id))
        .await?
        .is_some_and(|ex| scope_allows_media_type_list(&allowed_mts, ex.media_type));
    if !exists_in_scope {
        return Err(ArrError::not_found(format!(
            "Import exclusion {id} not found"
        )));
    }
    runtime
        .targets
        .remove_import_exclusion(ImportExclusionId::new(id))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "import_exclusion.deleted",
            None,
            audit_ctx,
            Some(json!({ "id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}
