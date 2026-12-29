//! Arr v3 `/config/naming*` and `/config/mediamanagement*` compatibility handlers.
//!
//! Owns reading and updating naming templates and media-management settings via `ImportService`.
//! Does *not* own naming template evaluation (`marquee-domain::naming`) or config storage.
//! Invariants: enforces pre-body `ArrRequireSystemSettings`, object JSON body, length/count/control-char
//! bounds matching `/api/v1/media-management`, strict enum parsing, and audit log emission.

use super::*;

const MAX_TEMPLATE_LEN: usize = 512;
const MAX_EXTENSIONS: usize = 100;
const MAX_EXTENSION_LEN: usize = 32;
const MAX_CUSTOM_COLON_LEN: usize = 32;
const MAX_RECYCLE_BIN_PATH_LEN: usize = 4096;
const MAX_RECYCLE_BIN_CLEANUP_DAYS: i64 = 3650;

fn validate_template_field(raw: &str, field: &str) -> Result<String, ArrError> {
    if raw.chars().count() > MAX_TEMPLATE_LEN {
        return Err(ArrError::bad_request(format!(
            "{field} must not exceed {MAX_TEMPLATE_LEN} characters"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(ArrError::bad_request(format!(
            "{field} cannot contain control characters"
        )));
    }
    Ok(raw.to_string())
}

async fn validate_recycle_bin_path(raw: &str) -> Result<Option<String>, ArrError> {
    if raw.chars().any(char::is_control) {
        return Err(ArrError::bad_request(
            "recycleBin must not contain control characters",
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_RECYCLE_BIN_PATH_LEN {
        return Err(ArrError::bad_request(format!(
            "recycleBin must not exceed {MAX_RECYCLE_BIN_PATH_LEN} characters"
        )));
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with("//") {
        return Err(ArrError::bad_request(
            "UNC and device-namespace paths are not permitted for recycleBin",
        ));
    }
    if trimmed.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(ArrError::bad_request(
            "recycleBin must not contain '..' segments",
        ));
    }
    let path = std::path::Path::new(trimmed);
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(ArrError::bad_request(
            "recycleBin must be an absolute path without '..' segments",
        ));
    }
    if marquee_core::media_fs::is_forbidden_system_path_async(path.to_path_buf())
        .await
        .map_err(|e| ArrError::internal(format!("Failed checking recycleBin path: {e}")))?
    {
        return Err(ArrError::bad_request(
            "recycleBin cannot target a forbidden system directory",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn format_colon_replacement(val: ColonReplacement, is_sonarr: bool) -> Value {
    if is_sonarr {
        json!(match val {
            ColonReplacement::Delete => 0,
            ColonReplacement::Dash => 1,
            ColonReplacement::SpaceDash => 2,
            ColonReplacement::SpaceDashSpace => 3,
            ColonReplacement::Smart => 4,
            ColonReplacement::Custom => 5,
        })
    } else {
        json!(match val {
            ColonReplacement::Delete => "delete",
            ColonReplacement::Dash => "dash",
            ColonReplacement::SpaceDash => "spaceDash",
            ColonReplacement::SpaceDashSpace => "spaceDashSpace",
            ColonReplacement::Smart => "smart",
            ColonReplacement::Custom => "custom",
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
        "customColonReplacementFormat": cfg.custom_colon_replacement,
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
    principal: crate::ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    if id != 1 {
        return Err(ArrError::not_found(format!("Naming config {id} not found")));
    }
    get_naming_config(state, scope, ArrPrincipal(principal.0)).await
}

pub async fn update_naming_config(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    crate::ArrRequireSystemSettings(principal): crate::ArrRequireSystemSettings,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request("Request body must be a JSON object"));
    }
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
    if let Some(v) = body.get("colonReplacementFormat") {
        let parsed = parse_colon_replacement(v)
            .ok_or_else(|| ArrError::bad_request("Invalid colonReplacementFormat value"))?;
        cfg.colon_replacement = parsed;
    }
    if let Some(v) = body.get("customColonReplacementFormat").and_then(Value::as_str) {
        if v.chars().count() > MAX_CUSTOM_COLON_LEN || v.chars().any(char::is_control) {
            return Err(ArrError::bad_request(format!(
                "customColonReplacementFormat must be at most {MAX_CUSTOM_COLON_LEN} characters without control characters"
            )));
        }
        cfg.custom_colon_replacement = v.to_string();
    }
    if let Some(v) = body.get("multiEpisodeStyle") {
        let parsed = parse_multi_episode_style(v)
            .ok_or_else(|| ArrError::bad_request("Invalid multiEpisodeStyle value"))?;
        cfg.multi_episode_style = parsed;
    }
    if let Some(v) = body.get("standardMovieFormat").and_then(Value::as_str) {
        cfg.movie_file_format = validate_template_field(v, "standardMovieFormat")?;
    }
    if let Some(v) = body.get("movieFolderFormat").and_then(Value::as_str) {
        cfg.movie_folder_format = validate_template_field(v, "movieFolderFormat")?;
    }
    if let Some(v) = body.get("standardEpisodeFormat").and_then(Value::as_str) {
        cfg.standard_episode_format = validate_template_field(v, "standardEpisodeFormat")?;
    }
    if let Some(v) = body.get("dailyEpisodeFormat").and_then(Value::as_str) {
        cfg.daily_episode_format = validate_template_field(v, "dailyEpisodeFormat")?;
    }
    if let Some(v) = body.get("animeEpisodeFormat").and_then(Value::as_str) {
        cfg.anime_episode_format = validate_template_field(v, "animeEpisodeFormat")?;
    }
    if let Some(v) = body.get("seriesFolderFormat").and_then(Value::as_str) {
        cfg.series_folder_format = validate_template_field(v, "seriesFolderFormat")?;
    }
    if let Some(v) = body.get("seasonFolderFormat").and_then(Value::as_str) {
        cfg.season_folder_format = validate_template_field(v, "seasonFolderFormat")?;
    }
    if let Some(v) = body.get("specialsFolderFormat").and_then(Value::as_str) {
        cfg.specials_folder_format = validate_template_field(v, "specialsFolderFormat")?;
    }
    runtime.importer.update_media_management_config(cfg).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media_management.config_updated",
            None,
            audit_ctx,
            Some(json!({ "section": "naming", "via": "arr_v3" })),
        )
        .await;
    get_naming_config(State(runtime), ArrScopeExt(scope), ArrPrincipal(principal)).await
}

pub async fn update_naming_config_by_id(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: crate::ArrRequireSystemSettings,
    audit_ctx: crate::ArrAuditContext,
    ArrId(id): ArrId,
    body: Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if id != 1 {
        return Err(ArrError::not_found(format!("Naming config {id} not found")));
    }
    update_naming_config(state, scope, principal, audit_ctx, body).await
}

fn parse_colon_replacement(v: &Value) -> Option<ColonReplacement> {
    if let Some(n) = v.as_i64() {
        return match n {
            0 => Some(ColonReplacement::Delete),
            1 => Some(ColonReplacement::Dash),
            2 => Some(ColonReplacement::SpaceDash),
            3 => Some(ColonReplacement::SpaceDashSpace),
            4 => Some(ColonReplacement::Smart),
            5 => Some(ColonReplacement::Custom),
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
        "smart" => Some(ColonReplacement::Smart),
        "custom" => Some(ColonReplacement::Custom),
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
        "createEmptyMovieFolders": cfg.create_empty_folders,
        "createEmptySeriesFolders": cfg.create_empty_folders,
    })))
}

pub async fn get_media_management_config_by_id(
    state: State<Arc<AppRuntime>>,
    principal: crate::ArrRequireSystemSettings,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    if id != 1 {
        return Err(ArrError::not_found(format!(
            "Media management config {id} not found"
        )));
    }
    get_media_management_config(state, ArrPrincipal(principal.0)).await
}

pub async fn update_media_management_config(
    State(runtime): State<Arc<AppRuntime>>,
    crate::ArrRequireSessionSystemSettings(principal): crate::ArrRequireSessionSystemSettings,
    crate::ArrAuditContext(audit_ctx): crate::ArrAuditContext,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if !body.is_object() {
        return Err(ArrError::bad_request("Request body must be a JSON object"));
    }
    let mut cfg = runtime.importer.get_media_management_config().await?;
    if let Some(v) = body.get("copyUsingHardlinks").and_then(Value::as_bool) {
        cfg.use_hardlinks = v;
    }
    if let Some(v) = body.get("importExtraFiles").and_then(Value::as_bool) {
        cfg.import_extra_files = v;
    }
    if let Some(v) = body.get("extraFileExtensions").and_then(Value::as_str) {
        let mut exts = Vec::new();
        for part in v.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.chars().count() > MAX_EXTENSION_LEN || trimmed.chars().any(char::is_control)
            {
                return Err(ArrError::bad_request(format!(
                    "Each extraFileExtensions entry must be <= {MAX_EXTENSION_LEN} chars without control characters"
                )));
            }
            exts.push(trimmed.to_string());
        }
        if exts.len() > MAX_EXTENSIONS {
            return Err(ArrError::bad_request(format!(
                "extraFileExtensions cannot exceed {MAX_EXTENSIONS} entries"
            )));
        }
        cfg.extra_file_extensions = exts;
    }
    if let Some(raw_rb) = body.get("recycleBin") {
        if raw_rb.is_null() {
            cfg.recycle_bin_path = None;
        } else {
            let s = raw_rb
                .as_str()
                .ok_or_else(|| ArrError::bad_request("recycleBin must be a string"))?;
            cfg.recycle_bin_path = validate_recycle_bin_path(s).await?;
        }
    }
    if let Some(raw_days) = body.get("recycleBinCleanupDays") {
        let v = raw_days
            .as_i64()
            .filter(|&d| (0..=MAX_RECYCLE_BIN_CLEANUP_DAYS).contains(&d))
            .ok_or_else(|| {
                ArrError::bad_request(format!(
                    "recycleBinCleanupDays must be an integer between 0 and {MAX_RECYCLE_BIN_CLEANUP_DAYS}"
                ))
            })?;
        cfg.recycle_bin_cleanup_days = v as u32;
    }
    if let Some(v) = body.get("enableMediaInfo").and_then(Value::as_bool) {
        cfg.use_ffprobe = v;
    }
    if let Some(v) = body.get("deleteEmptyFolders").and_then(Value::as_bool) {
        cfg.delete_empty_folders = v;
    }
    if let Some(v) = body
        .get("createEmptyMovieFolders")
        .or_else(|| body.get("createEmptySeriesFolders"))
        .and_then(Value::as_bool)
    {
        cfg.create_empty_folders = v;
    }
    runtime.importer.update_media_management_config(cfg).await?;
    let _ = runtime
        .auth
        .record_audit(
            Some(principal.user_id),
            "media_management.config_updated",
            None,
            audit_ctx,
            Some(json!({ "section": "media_management", "via": "arr_v3" })),
        )
        .await;
    get_media_management_config(State(runtime), ArrPrincipal(principal)).await
}

pub async fn update_media_management_config_by_id(
    state: State<Arc<AppRuntime>>,
    principal: crate::ArrRequireSessionSystemSettings,
    audit_ctx: crate::ArrAuditContext,
    ArrId(id): ArrId,
    body: Json<Value>,
) -> Result<Json<Value>, ArrError> {
    if id != 1 {
        return Err(ArrError::not_found(format!(
            "Media management config {id} not found"
        )));
    }
    update_media_management_config(state, principal, audit_ctx, body).await
}
