use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{
    AddImportExclusionInput, AppRuntime, CoreError, HealthSeverity, ImportExclusionView,
    PageRequest,
};
use marquee_domain::naming::{ColonReplacement, MultiEpisodeStyle};
use marquee_domain::parser::parse_release_name;
use marquee_domain::quality::resolve_quality_name;
use marquee_domain::{ExternalIdProvider, ImportExclusionId, MediaType, RootFolderId, TagId};

const MAX_PARSE_TITLE_LEN: usize = 2048;

use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScope, ArrScopeExt};

pub const LANGUAGES: &[(i32, &str)] = &[
    (1, "English"),
    (2, "French"),
    (3, "Spanish"),
    (4, "German"),
    (5, "Italian"),
    (6, "Danish"),
    (7, "Dutch"),
    (8, "Japanese"),
    (9, "Icelandic"),
    (10, "Chinese"),
    (11, "Russian"),
    (12, "Polish"),
    (13, "Vietnamese"),
    (14, "Swedish"),
    (15, "Norwegian"),
    (16, "Finnish"),
    (17, "Turkish"),
    (18, "Portuguese"),
    (19, "Flemish"),
    (20, "Greek"),
    (21, "Korean"),
    (22, "Hungarian"),
    (23, "Hebrew"),
    (24, "Lithuanian"),
    (25, "Czech"),
    (26, "Hindi"),
    (27, "Romanian"),
    (28, "Thai"),
    (29, "Bulgarian"),
    (30, "Ukrainian"),
    (31, "Arabic"),
    (-1, "Any"),
    (-2, "Original"),
];

pub async fn system_status(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let status = runtime.system.status().await;
    let general = runtime.settings.get_general().await?;
    let is_admin = principal.has_permission("system.settings");

    let (app_name, version, url_base) = match scope {
        ArrScope::Sonarr => ("Sonarr", "4.0.10.2544", "/sonarr".to_string()),
        ArrScope::Radarr => ("Radarr", "5.14.0.9383", "/radarr".to_string()),
        ArrScope::Unified => ("Radarr", "5.14.0.9383", String::new()),
        ArrScope::Library(lib_id) => {
            let lib = runtime.libraries.get(lib_id).await?;
            let (name, ver) = match lib.media_type {
                MediaType::Movie => ("Radarr", "5.14.0.9383"),
                MediaType::Series | MediaType::Anime => ("Sonarr", "4.0.10.2544"),
            };
            (name, ver, format!("/arr/library/{}", lib_id.as_i64()))
        }
    };

    Ok(Json(json!({
        "appName": app_name,
        "instanceName": general.instance_name,
        "version": version,
        "buildTime": status.started_at,
        "isDebug": false,
        "isProduction": true,
        "isAdmin": is_admin,
        "isUserInteractive": false,
        "startupPath": ".",
        "appData": "./data",
        "osName": status.os,
        "osVersion": status.arch,
        "isNetCore": true,
        "isLinux": cfg!(target_os = "linux"),
        "isOsx": cfg!(target_os = "macos"),
        "isWindows": cfg!(target_os = "windows"),
        "branch": "main",
        "authentication": "external",
        "databaseType": status.database_backend,
        "urlBase": url_base,
        "startTime": status.started_at,
        "runtimeName": "marquee-v2",
        "runtimeVersion": status.version,
    })))
}

pub async fn list_health(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let checks = runtime.system.health().await?;
    let out: Vec<Value> = checks
        .into_iter()
        .map(|c| {
            let typ = match c.severity {
                HealthSeverity::Ok => "ok",
                HealthSeverity::Warning => "warning",
                HealthSeverity::Error => "error",
            };
            json!({
                "source": c.source,
                "type": typ,
                "message": c.message,
                "wikiUrl": ""
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn list_diskspace(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let disks = runtime.system.diskspace().await?;
    let filtered = if principal.has_permission("system.settings") {
        disks
    } else {
        let libs = runtime.libraries.list().await?;
        let allowed_paths: HashSet<String> = libs
            .into_iter()
            .filter(|l| scope.allows_library(l.id, l.media_type))
            .flat_map(|l| l.root_folders.into_iter().map(|rf| rf.path))
            .collect();
        disks
            .into_iter()
            .filter(|d| allowed_paths.contains(&d.path))
            .collect()
    };
    let out: Vec<Value> = filtered
        .into_iter()
        .map(|d| {
            json!({
                "path": d.path,
                "label": d.label,
                "freeSpace": d.free_bytes,
                "totalSpace": d.total_bytes,
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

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
    let delay_profiles = runtime.quality.list_delay_profiles().await?;
    let release_profiles = runtime.quality.list_release_profiles().await?;

    let include_admin_refs = principal.has_permission("system.settings");
    let (indexers, download_clients) = if include_admin_refs {
        (
            runtime.acquisition.list_indexers().await?,
            runtime.acquisition.list_download_clients().await?,
        )
    } else {
        (Vec::new(), Vec::new())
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
    let updated = runtime.tags.rename(TagId::new(id), &body.label).await?;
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
    let tag_id = TagId::new(id);
    if !principal.has_permission("system.settings") {
        let tags = runtime.tags.list().await?;
        if let Some(summary) = tags.into_iter().find(|t| t.id == tag_id) {
            let admin_usages = summary.indexers
                + summary.download_clients
                + summary.delay_profiles
                + summary.release_profiles
                + summary.routing_rules;
            if admin_usages > 0 {
                return Err(ArrError::forbidden(
                    "Deleting a tag attached to indexers, download clients, quality profiles, or routing rules requires system.settings permission",
                ));
            }
        }
    }
    runtime.tags.delete(tag_id).await?;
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

// ---------------------------------------------------------------------------
// Languages (`/language`, `/language/{id}`, `/languageprofile`)
// ---------------------------------------------------------------------------

pub async fn list_languages(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let out: Vec<Value> = LANGUAGES
        .iter()
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn get_language(
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let Ok(id32) = i32::try_from(id) else {
        return Err(ArrError::not_found(format!("Language {id} not found")));
    };
    let (_, name) = LANGUAGES
        .iter()
        .find(|(lid, _)| *lid == id32)
        .ok_or_else(|| ArrError::not_found(format!("Language {id} not found")))?;
    Ok(Json(json!({ "id": id32, "name": name })))
}

pub async fn list_language_profiles(
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    Ok(Json(json!([
        {
            "id": 1,
            "name": "English",
            "upgradeAllowed": true,
            "cutoff": { "id": 1, "name": "English" },
            "languages": [
                { "language": { "id": 1, "name": "English" }, "allowed": true }
            ]
        }
    ])))
}

pub async fn get_language_profile(
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if id != 1 {
        return Err(ArrError::not_found(format!(
            "Language profile {id} not found"
        )));
    }
    Ok(Json(json!({
        "id": 1,
        "name": "English",
        "upgradeAllowed": true,
        "cutoff": { "id": 1, "name": "English" },
        "languages": [
            { "language": { "id": 1, "name": "English" }, "allowed": true }
        ]
    })))
}

// ---------------------------------------------------------------------------
// Config (`/config/naming`, `/config/naming/{id}`, `/config/mediamanagement`, `/config/mediamanagement/{id}`)
// ---------------------------------------------------------------------------

fn format_colon_replacement(val: ColonReplacement, is_sonarr: bool) -> Value {
    if is_sonarr {
        json!(match val {
            ColonReplacement::Delete => 0,
            ColonReplacement::Dash => 1,
            ColonReplacement::SpaceDash => 2,
            ColonReplacement::SpaceDashSpace => 3,
            ColonReplacement::Smart => 4,
        })
    } else {
        json!(match val {
            ColonReplacement::Delete => "delete",
            ColonReplacement::Dash => "dash",
            ColonReplacement::SpaceDash => "spaceDash",
            ColonReplacement::SpaceDashSpace => "spaceDashSpace",
            ColonReplacement::Smart => "smart",
        })
    }
}

fn format_multi_episode_style(val: MultiEpisodeStyle, is_sonarr: bool) -> Value {
    if is_sonarr {
        json!(match val {
            MultiEpisodeStyle::Extend => 0,
            MultiEpisodeStyle::Duplicate => 1,
            MultiEpisodeStyle::Repeat => 2,
            MultiEpisodeStyle::Scene => 3,
            MultiEpisodeStyle::Range => 4,
            MultiEpisodeStyle::PrefixedRange => 5,
        })
    } else {
        json!(match val {
            MultiEpisodeStyle::Extend => "extend",
            MultiEpisodeStyle::Duplicate => "duplicate",
            MultiEpisodeStyle::Repeat => "repeat",
            MultiEpisodeStyle::Scene => "scene",
            MultiEpisodeStyle::Range => "range",
            MultiEpisodeStyle::PrefixedRange => "prefixedRange",
        })
    }
}

pub async fn get_naming_config(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let is_sonarr = crate::scope_is_sonarr(&runtime, scope).await?;
    let cfg = runtime.importer.get_media_management_config().await?;
    Ok(Json(json!({
        "id": 1,
        "renameMovies": cfg.rename_movies,
        "renameEpisodes": cfg.rename_episodes,
        "replaceIllegalCharacters": cfg.replace_illegal_characters,
        "colonReplacementFormat": format_colon_replacement(cfg.colon_replacement, is_sonarr),
        "standardMovieFormat": cfg.movie_file_format,
        "movieFolderFormat": cfg.movie_folder_format,
        "standardEpisodeFormat": cfg.standard_episode_format,
        "dailyEpisodeFormat": cfg.daily_episode_format,
        "animeEpisodeFormat": cfg.anime_episode_format,
        "seriesFolderFormat": cfg.series_folder_format,
        "seasonFolderFormat": cfg.season_folder_format,
        "specialsFolderFormat": cfg.specials_folder_format,
        "multiEpisodeStyle": format_multi_episode_style(cfg.multi_episode_style, is_sonarr),
    })))
}

pub async fn get_naming_config_by_id(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.0.require_permission("system.settings")?;
    if id != 1 {
        return Err(ArrError::not_found(format!("Naming config {id} not found")));
    }
    get_naming_config(state, scope, principal).await
}

pub async fn update_naming_config(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let mut cfg = runtime.importer.get_media_management_config().await?;
    if let Some(v) = body.get("renameMovies").and_then(Value::as_bool) {
        cfg.rename_movies = v;
    }
    if let Some(v) = body.get("renameEpisodes").and_then(Value::as_bool) {
        cfg.rename_episodes = v;
    }
    if let Some(v) = body.get("replaceIllegalCharacters").and_then(Value::as_bool) {
        cfg.replace_illegal_characters = v;
    }
    if let Some(v) = body.get("colonReplacementFormat")
        && let Some(parsed) = parse_colon_replacement(v)
    {
        cfg.colon_replacement = parsed;
    }
    if let Some(v) = body.get("multiEpisodeStyle")
        && let Some(parsed) = parse_multi_episode_style(v)
    {
        cfg.multi_episode_style = parsed;
    }
    if let Some(v) = body.get("standardMovieFormat").and_then(Value::as_str) {
        cfg.movie_file_format = v.to_string();
    }
    if let Some(v) = body.get("movieFolderFormat").and_then(Value::as_str) {
        cfg.movie_folder_format = v.to_string();
    }
    if let Some(v) = body.get("standardEpisodeFormat").and_then(Value::as_str) {
        cfg.standard_episode_format = v.to_string();
    }
    if let Some(v) = body.get("dailyEpisodeFormat").and_then(Value::as_str) {
        cfg.daily_episode_format = v.to_string();
    }
    if let Some(v) = body.get("animeEpisodeFormat").and_then(Value::as_str) {
        cfg.anime_episode_format = v.to_string();
    }
    if let Some(v) = body.get("seriesFolderFormat").and_then(Value::as_str) {
        cfg.series_folder_format = v.to_string();
    }
    if let Some(v) = body.get("seasonFolderFormat").and_then(Value::as_str) {
        cfg.season_folder_format = v.to_string();
    }
    if let Some(v) = body.get("specialsFolderFormat").and_then(Value::as_str) {
        cfg.specials_folder_format = v.to_string();
    }
    runtime.importer.update_media_management_config(cfg).await?;
    get_naming_config(State(runtime), ArrScopeExt(scope), ArrPrincipal(principal)).await
}

pub async fn update_naming_config_by_id(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
    body: Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.0.require_permission("system.settings")?;
    if id != 1 {
        return Err(ArrError::not_found(format!("Naming config {id} not found")));
    }
    update_naming_config(state, scope, principal, body).await
}

fn parse_colon_replacement(v: &Value) -> Option<ColonReplacement> {
    if let Some(n) = v.as_i64() {
        return match n {
            0 => Some(ColonReplacement::Delete),
            1 => Some(ColonReplacement::Dash),
            2 => Some(ColonReplacement::SpaceDash),
            3 => Some(ColonReplacement::SpaceDashSpace),
            4 | 5 => Some(ColonReplacement::Smart),
            _ => None,
        };
    }
    let s = v.as_str()?;
    let norm: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match norm.as_str() {
        "delete" => Some(ColonReplacement::Delete),
        "dash" => Some(ColonReplacement::Dash),
        "spacedash" => Some(ColonReplacement::SpaceDash),
        "spacedashspace" => Some(ColonReplacement::SpaceDashSpace),
        "smart" | "custom" => Some(ColonReplacement::Smart),
        _ => None,
    }
}

fn parse_multi_episode_style(v: &Value) -> Option<MultiEpisodeStyle> {
    if let Some(n) = v.as_i64() {
        return match n {
            0 => Some(MultiEpisodeStyle::Extend),
            1 => Some(MultiEpisodeStyle::Duplicate),
            2 => Some(MultiEpisodeStyle::Repeat),
            3 => Some(MultiEpisodeStyle::Scene),
            4 => Some(MultiEpisodeStyle::Range),
            5 => Some(MultiEpisodeStyle::PrefixedRange),
            _ => None,
        };
    }
    let s = v.as_str()?;
    let norm: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    match norm.as_str() {
        "extend" => Some(MultiEpisodeStyle::Extend),
        "duplicate" => Some(MultiEpisodeStyle::Duplicate),
        "repeat" => Some(MultiEpisodeStyle::Repeat),
        "scene" => Some(MultiEpisodeStyle::Scene),
        "range" => Some(MultiEpisodeStyle::Range),
        "prefixedrange" => Some(MultiEpisodeStyle::PrefixedRange),
        _ => None,
    }
}

pub async fn get_media_management_config(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let cfg = runtime.importer.get_media_management_config().await?;
    Ok(Json(json!({
        "id": 1,
        "copyUsingHardlinks": cfg.use_hardlinks,
        "importExtraFiles": cfg.import_extra_files,
        "extraFileExtensions": cfg.extra_file_extensions.join(","),
        "recycleBin": cfg.recycle_bin_path.unwrap_or_default(),
        "recycleBinCleanupDays": cfg.recycle_bin_cleanup_days,
        "enableMediaInfo": cfg.use_ffprobe,
        "deleteEmptyFolders": cfg.delete_empty_folders,
        "createEmptyMovieFolders": false,
        "createEmptySeriesFolders": false,
    })))
}

pub async fn get_media_management_config_by_id(
    state: State<Arc<AppRuntime>>,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.0.require_permission("system.settings")?;
    if id != 1 {
        return Err(ArrError::not_found(format!(
            "Media management config {id} not found"
        )));
    }
    get_media_management_config(state, principal).await
}

pub async fn update_media_management_config(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("system.settings")?;
    let mut cfg = runtime.importer.get_media_management_config().await?;
    if let Some(v) = body.get("copyUsingHardlinks").and_then(Value::as_bool) {
        cfg.use_hardlinks = v;
    }
    if let Some(v) = body.get("importExtraFiles").and_then(Value::as_bool) {
        cfg.import_extra_files = v;
    }
    if let Some(v) = body.get("extraFileExtensions").and_then(Value::as_str) {
        cfg.extra_file_extensions = v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
    }
    if let Some(v) = body.get("recycleBin").and_then(Value::as_str) {
        let trimmed = v.trim();
        cfg.recycle_bin_path = (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    if let Some(v) = body.get("recycleBinCleanupDays").and_then(Value::as_i64) {
        cfg.recycle_bin_cleanup_days = v.clamp(0, 3650) as u32;
    }
    if let Some(v) = body.get("enableMediaInfo").and_then(Value::as_bool) {
        cfg.use_ffprobe = v;
    }
    if let Some(v) = body.get("deleteEmptyFolders").and_then(Value::as_bool) {
        cfg.delete_empty_folders = v;
    }
    runtime.importer.update_media_management_config(cfg).await?;
    get_media_management_config(State(runtime), ArrPrincipal(principal)).await
}

pub async fn update_media_management_config_by_id(
    state: State<Arc<AppRuntime>>,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
    body: Json<Value>,
) -> Result<Json<Value>, ArrError> {
    principal.0.require_permission("system.settings")?;
    if id != 1 {
        return Err(ArrError::not_found(format!(
            "Media management config {id} not found"
        )));
    }
    update_media_management_config(state, principal, body).await
}

// ---------------------------------------------------------------------------
// Release Parser (`/parse?title=...`)
// ---------------------------------------------------------------------------

pub async fn parse_release(
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let title = q
        .get_str("title")
        .ok_or_else(|| ArrError::bad_request("Query parameter 'title' is required"))?;
    if title.len() > MAX_PARSE_TITLE_LEN {
        return Err(ArrError::bad_request(format!(
            "title cannot exceed {MAX_PARSE_TITLE_LEN} bytes"
        )));
    }
    let parsed = parse_release_name(title);
    let quality_name = resolve_quality_name(&parsed);
    let ep_nums = if !parsed.episodes.is_empty() {
        parsed.episodes.clone()
    } else if let Some(ep) = parsed.episode {
        vec![ep]
    } else {
        vec![]
    };
    let abs_nums: Vec<i32> = parsed.absolute_episode.into_iter().collect();
    let full_season = parsed.season.is_some() && ep_nums.is_empty() && abs_nums.is_empty();
    Ok(Json(json!({
        "title": title,
        "parsedMovieInfo": {
            "movieTitles": [parsed.title],
            "year": parsed.year.unwrap_or(0),
            "edition": parsed.edition,
            "releaseGroup": parsed.release_group,
            "quality": {
                "quality": {
                    "name": quality_name,
                }
            },
        },
        "parsedEpisodeInfo": {
            "seriesTitle": parsed.title,
            "seasonNumber": parsed.season.unwrap_or(0),
            "episodeNumbers": ep_nums,
            "absoluteEpisodeNumbers": abs_nums,
            "fullSeason": full_season || parsed.is_batch,
            "releaseGroup": parsed.release_group,
            "quality": {
                "quality": {
                    "name": quality_name,
                }
            },
        }
    })))
}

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
        json!({
            "id": ex.id.as_i64(),
            "tvdbId": ex.tmdb_id,
            "tmdbId": ex.tmdb_id,
            "title": ex.title,
            "movieTitle": ex.title,
            "movieYear": ex.year.unwrap_or(0),
        })
    } else {
        json!({
            "id": ex.id.as_i64(),
            "tmdbId": ex.tmdb_id,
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
    principal.require_permission("library.view")?;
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
    principal.require_permission("library.view")?;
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
    principal.require_permission("library.view")?;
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

    // Sonarr clients send `tvdbId`; try resolving to TMDB via local catalog first.
    if tmdb_id.is_none()
        && let Some(tvdb_id) = body
            .get("tvdbId")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
            .filter(|v| *v > 0)
    {
        if let Ok(Some(local)) = runtime
            .catalog
            .find_by_external_id(ExternalIdProvider::Tvdb, &tvdb_id.to_string())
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
        if tmdb_id.is_none() {
            tmdb_id = Some(tvdb_id);
        }
    }

    let tmdb_id = tmdb_id.ok_or_else(|| {
        ArrError::bad_request("Import exclusion requires a positive 'tmdbId' or 'tvdbId'")
    })?;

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
