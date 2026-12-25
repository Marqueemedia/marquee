//! Arr v3 `/exclusions` and `/importlistexclusion` compatibility handlers.

use super::*;

// ---------------------------------------------------------------------------
// Import List Exclusions (`/exclusions`, `/importlistexclusion`)
// ---------------------------------------------------------------------------

async fn exclusion_matches_scope(
    runtime: &AppRuntime,
    scope: ArrScope,
    media_type: MediaType,
) -> Result<bool, ArrError> {
    match scope {
        ArrScope::Unified => Ok(true),
        ArrScope::Radarr => Ok(media_type == MediaType::Movie),
        ArrScope::Sonarr => Ok(matches!(media_type, MediaType::Series | MediaType::Anime)),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            Ok(lib.media_type == media_type)
        }
    }
}

async fn load_scoped_exclusions(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<ImportExclusionView>, ArrError> {
    let mut out = Vec::new();
    let mut page_num: u64 = 1;
    loop {
        let page = runtime
            .targets
            .list_import_exclusions(PageRequest {
                page: Some(page_num),
                page_size: Some(200),
            })
            .await?;
        for ex in page.items {
            if exclusion_matches_scope(runtime, scope, ex.media_type).await? {
                out.push(ex);
            }
        }
        if !page.has_more || page_num >= 100 {
            break;
        }
        page_num += 1;
    }
    Ok(out)
}

fn exclusion_to_arr_json(ex: &ImportExclusionView, is_sonarr: bool) -> Value {
    if is_sonarr {
        let tvdb_id = ex.tvdb_id.unwrap_or(0);
        let tmdb_id = ex.tmdb_id.unwrap_or(0);
        json!({
            "id": ex.id.as_i64(),
            "tvdbId": tvdb_id,
            "tmdbId": tmdb_id,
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

pub async fn list_import_exclusions(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let items = load_scoped_exclusions(&runtime, scope).await?;
    let out: Vec<Value> = items
        .iter()
        .map(|ex| exclusion_to_arr_json(ex, is_sonarr))
        .collect();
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
    let items = load_scoped_exclusions(&runtime, scope).await?;
    let total = items.len() as u64;
    let page = q.page().unwrap_or(1).max(1);
    let page_size = q.page_size().unwrap_or(20).clamp(1, 200);
    let offset = usize::try_from((page - 1).saturating_mul(page_size)).unwrap_or(usize::MAX);
    let records: Vec<Value> = items
        .iter()
        .skip(offset)
        .take(page_size as usize)
        .map(|ex| exclusion_to_arr_json(ex, is_sonarr))
        .collect();
    Ok(Json(json!({
        "page": page,
        "pageSize": page_size,
        "sortKey": q.sort_key().unwrap_or_else(|| "id".to_string()),
        "sortDirection": q.sort_direction().unwrap_or_else(|| "descending".to_string()),
        "totalRecords": total,
        "records": records,
    })))
}

pub async fn get_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let items = load_scoped_exclusions(&runtime, scope).await?;
    let found = items
        .into_iter()
        .find(|ex| ex.id.as_i64() == id)
        .ok_or_else(|| ArrError::not_found(format!("Import exclusion {id} not found")))?;
    Ok(Json(exclusion_to_arr_json(&found, is_sonarr)))
}

pub async fn create_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;

    let media_type = match scope {
        ArrScope::Radarr | ArrScope::Unified => MediaType::Movie,
        ArrScope::Sonarr => MediaType::Series,
        ArrScope::Library(lib_id) => runtime.libraries.get(lib_id).await?.media_type,
    };

    let mut tmdb_id = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0);
    let tvdb_id = body
        .get("tvdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| *v > 0);

    // Sonarr clients often send only `tvdbId`; enrich `tmdb_id` if locally known,
    // without ever copying `tvdb_id` into `tmdb_id`.
    if tmdb_id.is_none()
        && let Some(tvdb) = tvdb_id
        && let Ok(Some(local)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb.to_string())
            .await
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

    Ok((
        StatusCode::CREATED,
        Json(exclusion_to_arr_json(&saved, is_sonarr)),
    ))
}

pub async fn delete_import_exclusion(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.manage")?;
    let items = load_scoped_exclusions(&runtime, scope).await?;
    if !items.iter().any(|ex| ex.id.as_i64() == id) {
        return Err(ArrError::not_found(format!(
            "Import exclusion {id} not found"
        )));
    }
    runtime
        .targets
        .remove_import_exclusion(ImportExclusionId::new(id))
        .await?;
    Ok(StatusCode::OK)
}
