//! Arr v3 `/config/naming*` and `/config/mediamanagement*` compatibility handlers.

use super::*;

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

