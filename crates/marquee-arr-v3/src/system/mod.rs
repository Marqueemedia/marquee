//! Arr v3 compatibility handlers for `/system/status`, `/health`, `/diskspace`, `/language*`,
//! and `/parse`, re-exporting tag/root-folder, naming/media-management config, and import
//! exclusion handlers from focused submodules.

mod config;
mod exclusions;
mod ops;
mod tags_roots;

pub use config::{
    get_media_management_config, get_media_management_config_by_id, get_naming_config,
    get_naming_config_by_id, update_media_management_config, update_media_management_config_by_id,
    update_naming_config, update_naming_config_by_id,
};
pub use exclusions::{
    create_import_exclusion, delete_import_exclusion, get_import_exclusion, list_import_exclusions,
    list_import_exclusions_paged,
};
pub use ops::{
    browse_filesystem, filesystem_type, get_log_file, get_task, list_backups, list_log_files,
    list_logs, list_tasks, list_updates,
};
pub use tags_roots::{
    create_root_folder, create_tag, delete_root_folder, delete_tag, get_root_folder, get_tag,
    list_root_folders, list_tag_details, list_tags, update_tag,
};

pub(super) use std::collections::{HashMap, HashSet};
pub(super) use std::sync::Arc;

pub(super) use axum::{Json, extract::State, http::StatusCode};
pub(super) use serde::Deserialize;
pub(super) use serde_json::{Value, json};

pub(super) use marquee_core::{
    AddImportExclusionInput, AppRuntime, CoreError, HealthSeverity, ImportExclusionView,
    PageRequest,
};
pub(super) use marquee_domain::naming::{ColonReplacement, MultiEpisodeStyle};
pub(super) use marquee_domain::parser::parse_release_name;
pub(super) use marquee_domain::quality::resolve_quality_name;
pub(super) use marquee_domain::{
    ExternalIdProvider, ImportExclusionId, MediaType, RootFolderId, TagId,
};

const MAX_PARSE_TITLE_LEN: usize = 2048;

pub(super) use crate::{ArrError, ArrId, ArrPrincipal, ArrQuery, ArrScope, ArrScopeExt};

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

    let base_path = crate::media::extract_public_base_path(&general.public_url);
    let (app_name, version, scope_prefix) = match scope {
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
    let url_base = format!("{base_path}{scope_prefix}");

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
    let filtered = if matches!(scope, ArrScope::Unified) && principal.has_permission("system.settings") {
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
// Release Parser (`/parse?title=...`)
// ---------------------------------------------------------------------------

pub async fn parse_release(
    ArrPrincipal(principal): ArrPrincipal,
    q: crate::ArrQuery,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let title = q
        .get_non_empty_str("title")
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
    let langs = crate::media::arr_languages_from_parsed(&parsed);
    Ok(Json(json!({
        "title": title,
        "parsedMovieInfo": {
            "movieTitles": [parsed.title],
            "year": parsed.year.unwrap_or(0),
            "edition": parsed.edition,
            "releaseGroup": parsed.release_group,
            "languages": langs,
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
            "languages": langs,
            "quality": {
                "quality": {
                    "name": quality_name,
                }
            },
        }
    })))
}

