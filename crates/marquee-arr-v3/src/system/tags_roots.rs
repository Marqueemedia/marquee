//! Arr v3 `/tag*` and `/rootfolder*` compatibility handlers.
//!
//! Owns tag listing/detail/CRUD and root-folder listing/create/delete handlers delegating strictly
//! to `TagService`, `LibraryService`, and `SystemService`.
//! Does *not* own tag storage (`marquee-core::tags`) or filesystem validation (`marquee-core::libraries`).
//! Invariants: basic `/tag` routes use single-table `list_basic`/`get_basic`/`find_by_name`;
//! `/tag/detail` aggregates target references in a single O(targets) pass and filters delay/release
//! profiles by resolved `ArrScope`; mutations enforce pre-body RBAC and emit audit log entries.

use super::*;

#[derive(Debug, Deserialize)]
pub struct ArrTagBody {
    pub label: String,
}

pub async fn list_tags(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tags = runtime.tags.list_basic().await?;
    let out: Vec<Value> = tags
        .into_iter()
        .map(|(id, name)| {
            json!({
                "id": id.as_i64(),
                "label": name,
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

fn rule_scope_visible(
    rule_scope: marquee_domain::RuleMediaScope,
    allowed_mts: &Option<Vec<MediaType>>,
) -> bool {
    let Some(mts) = allowed_mts else {
        return true;
    };
    match rule_scope {
        marquee_domain::RuleMediaScope::Any => true,
        marquee_domain::RuleMediaScope::Movie => mts.contains(&MediaType::Movie),
        marquee_domain::RuleMediaScope::Series => mts.contains(&MediaType::Series),
        marquee_domain::RuleMediaScope::Anime => mts.contains(&MediaType::Anime),
    }
}

pub async fn list_tag_details(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let allowed_mts = crate::resolve_scope_media_types(&runtime, scope).await?;
    let tags = runtime.tags.list_basic().await?;
    let libs = runtime.libraries.list().await?;
    let lib_media_types: HashMap<i64, MediaType> = libs
        .iter()
        .filter(|l| scope.allows_library(l.id, l.media_type))
        .map(|l| (l.id.as_i64(), l.media_type))
        .collect();
    let targets = crate::media::list_scoped_targets(&runtime, scope).await?;

    // Single-pass O(targets) aggregation instead of O(tags * targets).
    let mut movie_ids_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    let mut series_ids_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    for target in &targets {
        let Some(mt) = lib_media_types.get(&target.library_id.as_i64()) else {
            continue;
        };
        let tid = target.id.as_i64();
        match mt {
            MediaType::Movie => {
                for &tag_id in &target.tag_ids {
                    movie_ids_by_tag.entry(tag_id).or_default().push(tid);
                }
            }
            MediaType::Series | MediaType::Anime => {
                for &tag_id in &target.tag_ids {
                    series_ids_by_tag.entry(tag_id).or_default().push(tid);
                }
            }
        }
    }

    let include_admin_refs = principal.has_permission("system.settings");
    let mut delay_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    let mut release_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    let mut indexer_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    let mut client_by_tag: HashMap<TagId, Vec<i64>> = HashMap::new();
    if include_admin_refs {
        for d in runtime.quality.list_delay_profiles().await? {
            if !rule_scope_visible(d.media_type, &allowed_mts) {
                continue;
            }
            for tag_id in d.tag_ids {
                delay_by_tag.entry(tag_id).or_default().push(d.id.as_i64());
            }
        }
        for r in runtime.quality.list_release_profiles().await? {
            if !rule_scope_visible(r.media_type, &allowed_mts) {
                continue;
            }
            for tag_id in r.tag_ids {
                release_by_tag.entry(tag_id).or_default().push(r.id.as_i64());
            }
        }
        for i in runtime.acquisition.list_indexers().await? {
            for tag_id in i.tag_ids {
                indexer_by_tag.entry(tag_id).or_default().push(i.id.as_i64());
            }
        }
        for c in runtime.acquisition.list_download_clients().await? {
            for tag_id in c.tag_ids {
                client_by_tag.entry(tag_id).or_default().push(c.id.as_i64());
            }
        }
    }

    let out: Vec<Value> = tags
        .into_iter()
        .map(|(tag_id, name)| {
            let mut obj = json!({
                "id": tag_id.as_i64(),
                "label": name,
                "delayProfileIds": delay_by_tag.remove(&tag_id).unwrap_or_default(),
                "notificationIds": [],
                "restrictionIds": release_by_tag.remove(&tag_id).unwrap_or_default(),
                "importListIds": [],
                "movieIds": movie_ids_by_tag.remove(&tag_id).unwrap_or_default(),
                "seriesIds": series_ids_by_tag.remove(&tag_id).unwrap_or_default(),
            });
            if include_admin_refs
                && let Some(map) = obj.as_object_mut()
            {
                map.insert(
                    "indexerIds".to_string(),
                    json!(indexer_by_tag.remove(&tag_id).unwrap_or_default()),
                );
                map.insert(
                    "downloadClientIds".to_string(),
                    json!(client_by_tag.remove(&tag_id).unwrap_or_default()),
                );
            }
            obj
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn get_tag(
    State(runtime): State<Arc<AppRuntime>>,
    crate::ArrRequireLibraryView(_principal): crate::ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    let (tag_id, name) = runtime
        .tags
        .get_basic(TagId::new(id))
        .await?
        .ok_or_else(|| ArrError::not_found(format!("Tag {id} not found")))?;
    Ok(Json(json!({
        "id": tag_id.as_i64(),
        "label": name,
    })))
}

pub async fn create_tag(
    State(runtime): State<Arc<AppRuntime>>,
    crate::ArrRequireLibraryManage(principal): crate::ArrRequireLibraryManage,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    Json(body): Json<ArrTagBody>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    let label = marquee_core::tags::normalize_tag_name(&body.label)?;
    match runtime.tags.create(&label).await {
        Ok(created) => {
            let _ = runtime
                .auth
                .record_audit(
                    Some(principal.user_id),
                    "tag.created",
                    None,
                    audit_ctx,
                    Some(json!({ "tag_id": created.id.as_i64(), "label": created.name, "via": "arr_v3" })),
                )
                .await;
            Ok((
                StatusCode::CREATED,
                Json(json!({
                    "id": created.id.as_i64(),
                    "label": created.name,
                })),
            ))
        }
        // Radarr/Sonarr treat POST /tag idempotently if label already exists.
        Err(CoreError::Conflict(_)) => {
            if let Some((id, name)) = runtime.tags.find_by_name(&label).await? {
                return Ok((
                    StatusCode::OK,
                    Json(json!({
                        "id": id.as_i64(),
                        "label": name,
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
    crate::ArrRequireLibraryManage(principal): crate::ArrRequireLibraryManage,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    ArrId(id): ArrId,
    Json(body): Json<ArrTagBody>,
) -> Result<Json<Value>, ArrError> {
    let updated = runtime
        .tags
        .rename_for_actor(
            TagId::new(id),
            &body.label,
            principal.has_permission("system.settings"),
        )
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "tag.renamed",
            None,
            audit_ctx,
            Some(json!({ "tag_id": updated.id.as_i64(), "label": updated.name, "via": "arr_v3" })),
        )
        .await;
    Ok(Json(json!({
        "id": updated.id.as_i64(),
        "label": updated.name,
    })))
}

pub async fn delete_tag(
    State(runtime): State<Arc<AppRuntime>>,
    crate::ArrRequireLibraryDelete(principal): crate::ArrRequireLibraryDelete,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    runtime
        .tags
        .delete_for_actor(TagId::new(id), principal.has_permission("system.settings"))
        .await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "tag.deleted",
            None,
            audit_ctx,
            Some(json!({ "tag_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}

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
    crate::ArrRequireLibraryManageAndSystemSettings(principal): crate::ArrRequireLibraryManageAndSystemSettings,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    Json(body): Json<ArrAddRootFolderBody>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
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
        let mut iter = libs.into_iter();
        iter.next()
            .ok_or_else(|| ArrError::bad_request("No matching library exists for this Arr scope"))?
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
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "library.root_folder_added",
            None,
            audit_ctx,
            Some(json!({
                "library_id": target_lib.id.as_i64(),
                "root_folder_id": rf.id.as_i64(),
                "path": rf.path,
                "via": "arr_v3",
            })),
        )
        .await;
    let free_space = runtime
        .system
        .diskspace()
        .await
        .ok()
        .and_then(|disks| disks.into_iter().find(|d| d.path == rf.path).map(|d| d.free_bytes))
        .unwrap_or(0);
    let accessible = tokio::fs::metadata(&rf.path)
        .await
        .is_ok_and(|m| m.is_dir());
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": rf.id.as_i64(),
            "path": rf.path,
            "accessible": accessible,
            "freeSpace": free_space,
            "unmappedFolders": [],
            "libraryId": target_lib.id.as_i64(),
        })),
    ))
}

pub async fn get_root_folder(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrRequireLibraryView(_principal): crate::ArrRequireLibraryView,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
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
    crate::ArrRequireSystemSettings(principal): crate::ArrRequireSystemSettings,
    crate::ArrRequireLibraryDelete(_del): crate::ArrRequireLibraryDelete,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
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
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "library.root_folder_deleted",
            None,
            audit_ctx,
            Some(json!({ "root_folder_id": id, "via": "arr_v3" })),
        )
        .await;
    Ok(StatusCode::OK)
}
