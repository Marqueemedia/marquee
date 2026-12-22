//! Arr v3 `/tag*` and `/rootfolder*` compatibility handlers.

use super::*;

// ---------------------------------------------------------------------------
// Tags (`/tag`, `/tag/{id}`, `/tag/detail`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ArrTagBody {
    pub label: String,
}

pub async fn list_tags(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tags = runtime.tags.list().await?;
    let out: Vec<Value> = tags
        .into_iter()
        .map(|t| {
            json!({
                "id": t.id.as_i64(),
                "label": t.name,
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn list_tag_details(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tags = runtime.tags.list().await?;
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<i64, MediaType> = libs
        .iter()
        .filter(|l| scope.allows_library(l.id, l.media_type))
        .map(|l| (l.id.as_i64(), l.media_type))
        .collect();
    let targets = crate::media::list_scoped_targets(&runtime, scope).await?;
    let include_admin_refs = principal.has_permission("system.settings");
    let (delay_profiles, release_profiles, indexers, download_clients) = if include_admin_refs {
        (
            runtime.quality.list_delay_profiles().await?,
            runtime.quality.list_release_profiles().await?,
            runtime.acquisition.list_indexers().await?,
            runtime.acquisition.list_download_clients().await?,
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new())
    };
    let out: Vec<Value> = tags
        .into_iter()
        .map(|t| {
            let mut movie_ids = Vec::new();
            let mut series_ids = Vec::new();
            for target in &targets {
                if !target.tag_ids.contains(&t.id) {
                    continue;
                }
                match lib_media_types.get(&target.library_id.as_i64()) {
                    Some(MediaType::Movie) => movie_ids.push(target.id.as_i64()),
                    Some(MediaType::Series | MediaType::Anime) => {
                        series_ids.push(target.id.as_i64())
                    }
                    None => {}
                }
            }
            let delay_profile_ids: Vec<i64> = delay_profiles
                .iter()
                .filter(|d| d.tag_ids.contains(&t.id))
                .map(|d| d.id.as_i64())
                .collect();
            let restriction_ids: Vec<i64> = release_profiles
                .iter()
                .filter(|r| r.tag_ids.contains(&t.id))
                .map(|r| r.id.as_i64())
                .collect();
            let indexer_ids: Vec<i64> = indexers
                .iter()
                .filter(|i| i.tag_ids.contains(&t.id))
                .map(|i| i.id.as_i64())
                .collect();
            let download_client_ids: Vec<i64> = download_clients
                .iter()
                .filter(|c| c.tag_ids.contains(&t.id))
                .map(|c| c.id.as_i64())
                .collect();
            let mut obj = json!({
                "id": t.id.as_i64(),
                "label": t.name,
                "delayProfileIds": delay_profile_ids,
                "notificationIds": [],
                "restrictionIds": restriction_ids,
                "importListIds": [],
                "movieIds": movie_ids,
                "seriesIds": series_ids,
            });
            if include_admin_refs
                && let Some(map) = obj.as_object_mut()
            {
                map.insert("indexerIds".to_string(), json!(indexer_ids));
                map.insert("downloadClientIds".to_string(), json!(download_client_ids));
            }
            obj
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn get_tag(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tags = runtime.tags.list().await?;
    let tag = tags
        .into_iter()
        .find(|t| t.id.as_i64() == id)
        .ok_or_else(|| ArrError::not_found(format!("Tag {id} not found")))?;
    Ok(Json(json!({
        "id": tag.id.as_i64(),
        "label": tag.name,
    })))
}

pub async fn create_tag(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<ArrTagBody>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    let label = marquee_core::tags::normalize_tag_name(&body.label)?;
    // Radarr/Sonarr treat POST /tag idempotently if label already exists.
    let existing = runtime.tags.list().await?;
    if let Some(found) = existing
        .into_iter()
        .find(|t| t.name.eq_ignore_ascii_case(&label))
    {
        return Ok((
            StatusCode::OK,
            Json(json!({
                "id": found.id.as_i64(),
                "label": found.name,
            })),
        ));
    }
    match runtime.tags.create(&label).await {
        Ok(created) => Ok((
            StatusCode::CREATED,
            Json(json!({
                "id": created.id.as_i64(),
                "label": created.name,
            })),
        )),
        Err(CoreError::Conflict(_)) => {
            let refreshed = runtime.tags.list().await?;
            if let Some(found) = refreshed
                .into_iter()
                .find(|t| t.name.eq_ignore_ascii_case(&label))
            {
                return Ok((
                    StatusCode::OK,
                    Json(json!({
                        "id": found.id.as_i64(),
                        "label": found.name,
                    })),
                ));
            }
            Err(ArrError::internal("Tag conflict could not be resolved"))
        }
        Err(err) => Err(err.into()),
    }
}

pub async fn update_tag(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<ArrTagBody>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let updated = runtime
        .tags
        .rename_for_actor(
            TagId::new(id),
            &body.label,
            principal.has_permission("system.settings"),
        )
        .await?;
    Ok(Json(json!({
        "id": updated.id.as_i64(),
        "label": updated.name,
    })))
}

pub async fn delete_tag(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    runtime
        .tags
        .delete_for_actor(TagId::new(id), principal.has_permission("system.settings"))
        .await?;
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Root Folders (`/rootfolder`, `/rootfolder/{id}`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrAddRootFolderBody {
    pub path: String,
    pub library_id: Option<i64>,
}

pub async fn list_root_folders(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let libs = runtime.libraries.list().await?;
    let disks = runtime.system.diskspace().await.unwrap_or_default();
    let disk_map: HashMap<String, u64> = disks
        .into_iter()
        .map(|d| (d.path, d.free_bytes))
        .collect();

    let mut out = Vec::new();
    for lib in libs {
        if !scope.allows_library(lib.id, lib.media_type) {
            continue;
        }
        for rf in lib.root_folders {
            let free_space = disk_map.get(&rf.path).copied().unwrap_or(0);
            let accessible = tokio::fs::metadata(&rf.path)
                .await
                .is_ok_and(|m| m.is_dir());
            out.push(json!({
                "id": rf.id.as_i64(),
                "path": rf.path,
                "accessible": accessible,
                "freeSpace": free_space,
                "unmappedFolders": [],
                "libraryId": lib.id.as_i64(),
            }));
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn create_root_folder(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<ArrAddRootFolderBody>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    principal.require_permission("system.settings")?;
    let libs: Vec<_> = runtime
        .libraries
        .list()
        .await?
        .into_iter()
        .filter(|l| scope.allows_library(l.id, l.media_type))
        .collect();
    let target_lib = if let Some(req_lib_id) = body.library_id {
        libs.into_iter()
            .find(|l| l.id.as_i64() == req_lib_id)
            .ok_or_else(|| {
                ArrError::bad_request(format!(
                    "Library {req_lib_id} does not exist or is outside this Arr scope"
                ))
            })?
    } else if libs.len() == 1 {
        libs.into_iter().next().unwrap()
    } else if libs.is_empty() {
        return Err(ArrError::bad_request(
            "No matching library exists for this Arr scope",
        ));
    } else {
        return Err(ArrError::bad_request(
            "Multiple libraries match this Arr scope; specify libraryId or use a library-scoped endpoint",
        ));
    };

    let rf = runtime
        .libraries
        .add_root_folder(target_lib.id, &body.path, false)
        .await?;
    let accessible = tokio::fs::metadata(&rf.path)
        .await
        .is_ok_and(|m| m.is_dir());
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": rf.id.as_i64(),
            "path": rf.path,
            "accessible": accessible,
            "freeSpace": 0,
            "unmappedFolders": [],
            "libraryId": target_lib.id.as_i64(),
        })),
    ))
}

pub async fn get_root_folder(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let libs = runtime.libraries.list().await?;
    let disks = runtime.system.diskspace().await.unwrap_or_default();
    let disk_map: HashMap<String, u64> = disks
        .into_iter()
        .map(|d| (d.path, d.free_bytes))
        .collect();
    for lib in libs {
        if !scope.allows_library(lib.id, lib.media_type) {
            continue;
        }
        if let Some(rf) = lib.root_folders.into_iter().find(|r| r.id.as_i64() == id) {
            let free_space = disk_map.get(&rf.path).copied().unwrap_or(0);
            let accessible = tokio::fs::metadata(&rf.path)
                .await
                .is_ok_and(|m| m.is_dir());
            return Ok(Json(json!({
                "id": rf.id.as_i64(),
                "path": rf.path,
                "accessible": accessible,
                "freeSpace": free_space,
                "unmappedFolders": [],
                "libraryId": lib.id.as_i64(),
            })));
        }
    }
    Err(ArrError::not_found(format!("Root folder {id} not found")))
}

pub async fn delete_root_folder(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let libs = runtime.libraries.list().await?;
    let belongs = libs.iter().any(|l| {
        scope.allows_library(l.id, l.media_type)
            && l.root_folders.iter().any(|rf| rf.id.as_i64() == id)
    });
    if !belongs {
        return Err(ArrError::not_found(format!("Root folder {id} not found")));
    }
    runtime
        .libraries
        .delete_root_folder(RootFolderId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

