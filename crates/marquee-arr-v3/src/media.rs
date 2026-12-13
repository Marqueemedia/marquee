use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path as FsPath;
use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, CreateVersionTargetInput, EnqueueJobRequest, EvaluateRoutingInput,
    JOB_MISSING_UPGRADE_SWEEP, LibraryView, MediaFileView, MediaItemDetail, PageRequest,
    TargetListFilter, UpdateVersionTargetInput, UpsertMovieInput, UpsertSeriesInput,
    VersionTargetDetail,
};
use marquee_domain::{
    EpisodeId, EpisodeOrdering, ExternalIdProvider, LibraryId, MediaFileId, MediaType,
    MinimumAvailability, MonitorPreset, QualityProfileId, QueueClass, RootFolderId, RoutingMode,
    RoutingRuleId, RoutingStage, SeriesType, SourceKind, TagId, VersionTargetId,
};

use crate::quality::canonical_quality_id;
use crate::{ArrError, ArrId, ArrPrincipal, ArrScope, ArrScopeExt};

fn ext_id_int(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<i32> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .and_then(|e| e.external_id.parse::<i32>().ok())
}

fn ext_id_str(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<String> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .map(|e| e.external_id.clone())
}

fn root_folder_path_map(libs: &[LibraryView]) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    for l in libs {
        for rf in &l.root_folders {
            map.insert(rf.id.as_i64(), rf.path.clone());
        }
    }
    map
}

fn join_abs_path(root: &str, rel: &str) -> String {
    if rel.is_empty() {
        return root.to_string();
    }
    if FsPath::new(rel).is_absolute() {
        return rel.to_string();
    }
    format!(
        "{}/{}",
        root.trim_end_matches('/'),
        rel.trim_start_matches('/')
    )
}

fn arr_quality_payload(tier: Option<&str>) -> Value {
    let name = tier.unwrap_or("Unknown");
    json!({
        "quality": {
            "id": canonical_quality_id(name),
            "name": name,
        },
        "revision": {
            "version": 1,
            "real": 0,
            "isRepack": false,
        }
    })
}

fn movie_file_to_arr_json(
    file: &MediaFileView,
    target_id: i64,
    folder_abs: &str,
) -> Value {
    let full_path = join_abs_path(folder_abs, &file.relative_path);
    json!({
        "id": file.id.as_i64(),
        "movieId": target_id,
        "relativePath": file.relative_path,
        "path": full_path,
        "size": file.size_bytes,
        "dateAdded": file.discovered_at,
        "releaseGroup": file.release_group.clone().unwrap_or_default(),
        "edition": file.edition.clone().unwrap_or_default(),
        "quality": arr_quality_payload(file.quality_tier.as_deref()),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "languages": [{ "id": 1, "name": "English" }],
        "mediaInfo": {
            "videoCodec": file.video_codec.clone().unwrap_or_default(),
            "audioCodec": file.audio_codec.clone().unwrap_or_default(),
            "audioChannels": file.audio_channels.clone().unwrap_or_default(),
            "videoDynamicRange": file.hdr_format.clone().unwrap_or_default(),
            "resolution": file.resolution.clone().unwrap_or_default(),
        }
    })
}

fn episode_file_to_arr_json(
    file: &MediaFileView,
    target_id: i64,
    season_number: i32,
    folder_abs: &str,
) -> Value {
    let full_path = join_abs_path(folder_abs, &file.relative_path);
    json!({
        "id": file.id.as_i64(),
        "seriesId": target_id,
        "seasonNumber": season_number,
        "relativePath": file.relative_path,
        "path": full_path,
        "size": file.size_bytes,
        "dateAdded": file.discovered_at,
        "releaseGroup": file.release_group.clone().unwrap_or_default(),
        "quality": arr_quality_payload(file.quality_tier.as_deref()),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "languages": [{ "id": 1, "name": "English" }],
        "mediaInfo": {
            "videoCodec": file.video_codec.clone().unwrap_or_default(),
            "audioCodec": file.audio_codec.clone().unwrap_or_default(),
            "audioChannels": file.audio_channels.clone().unwrap_or_default(),
            "videoDynamicRange": file.hdr_format.clone().unwrap_or_default(),
            "resolution": file.resolution.clone().unwrap_or_default(),
        }
    })
}

fn movie_to_arr_json(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    rf_map: &HashMap<i64, String>,
) -> Value {
    let s = &target.summary;
    let root_path = rf_map
        .get(&s.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root_path, &s.folder_path);
    let primary_file = target
        .files
        .first()
        .map(|f| movie_file_to_arr_json(f, s.id.as_i64(), &folder_abs));
    let min_avail = match s.minimum_availability {
        MinimumAvailability::Announced => "announced",
        MinimumAvailability::InCinemas => "inCinemas",
        MinimumAvailability::Released => "released",
    };
    let images = item
        .poster_url
        .as_ref()
        .map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u, "url": u })])
        .unwrap_or_default();

    json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "sortTitle": item.sort_title,
        "sizeOnDisk": s.total_size_bytes,
        "status": item.status,
        "overview": item.overview.clone().unwrap_or_default(),
        "inCinemas": item.movie_details.as_ref().and_then(|d| d.in_cinemas_date.clone()),
        "digitalRelease": item.movie_details.as_ref().and_then(|d| d.digital_release_date.clone()),
        "physicalRelease": item.movie_details.as_ref().and_then(|d| d.physical_release_date.clone()),
        "images": images,
        "year": item.year.unwrap_or(0),
        "hasFile": s.file_count > 0,
        "movieFileId": target.files.first().map(|f| f.id.as_i64()).unwrap_or(0),
        "movieFile": primary_file,
        "path": folder_abs,
        "rootFolderPath": root_path,
        "qualityProfileId": s.quality_profile_id.map(|p| p.as_i64()).unwrap_or(0),
        "monitored": s.monitored,
        "minimumAvailability": min_avail,
        "isAvailable": true,
        "runtime": item.runtime_mins.unwrap_or(0),
        "imdbId": ext_id_str(item, ExternalIdProvider::Imdb),
        "tmdbId": ext_id_int(item, ExternalIdProvider::TmdbMovie).unwrap_or(0),
        "genres": item.genres.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "tags": s.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
        "added": s.created_at,
        "statistics": {
            "movieFileCount": s.file_count,
            "sizeOnDisk": s.total_size_bytes,
        },
    })
}

fn series_to_arr_json(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    rf_map: &HashMap<i64, String>,
) -> Value {
    let s = &target.summary;
    let root_path = rf_map
        .get(&s.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root_path, &s.folder_path);

    // Aggregate per-season stats
    let mut season_stats: BTreeMap<i32, (i32, i32, i32, bool)> = BTreeMap::new();
    for ep in &target.episodes {
        let entry = season_stats
            .entry(ep.season_number)
            .or_insert((0, 0, 0, false));
        entry.0 += 1; // total
        if ep.monitored {
            entry.1 += 1; // monitored
            entry.3 = true;
        }
        if ep.has_file {
            entry.2 += 1; // file count
        }
    }

    let seasons: Vec<Value> = season_stats
        .into_iter()
        .map(|(sn, (total, mon, files, any_mon))| {
            let pct = if total > 0 {
                (f64::from(files) / f64::from(total)) * 100.0
            } else {
                0.0
            };
            json!({
                "seasonNumber": sn,
                "monitored": any_mon,
                "statistics": {
                    "episodeFileCount": files,
                    "episodeCount": mon,
                    "totalEpisodeCount": total,
                    "sizeOnDisk": 0,
                    "percentOfEpisodes": pct,
                }
            })
        })
        .collect();

    let series_type = item
        .series_details
        .as_ref()
        .map(|d| d.series_type.as_str())
        .unwrap_or("standard");
    let images = item
        .poster_url
        .as_ref()
        .map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u, "url": u })])
        .unwrap_or_default();
    let total_eps = target.episodes.len() as i32;
    let pct = if total_eps > 0 {
        (f64::from(s.available_episode_count) / f64::from(total_eps)) * 100.0
    } else {
        0.0
    };

    json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "sortTitle": item.sort_title,
        "status": item.status,
        "ended": item.status.eq_ignore_ascii_case("ended"),
        "overview": item.overview.clone().unwrap_or_default(),
        "network": item.series_details.as_ref().and_then(|d| d.network_name.clone()).unwrap_or_default(),
        "images": images,
        "seasons": seasons,
        "year": item.year.unwrap_or(0),
        "path": folder_abs,
        "rootFolderPath": root_path,
        "qualityProfileId": s.quality_profile_id.map(|p| p.as_i64()).unwrap_or(0),
        "languageProfileId": 1,
        "seasonFolder": s.use_season_folders,
        "monitored": s.monitored,
        "runtime": item.runtime_mins.unwrap_or(0),
        "tvdbId": ext_id_int(item, ExternalIdProvider::Tvdb).unwrap_or(0),
        "tmdbId": ext_id_int(item, ExternalIdProvider::TmdbTv).unwrap_or(0),
        "tvMazeId": ext_id_int(item, ExternalIdProvider::Tvmaze).unwrap_or(0),
        "imdbId": ext_id_str(item, ExternalIdProvider::Imdb),
        "seriesType": series_type,
        "genres": item.genres.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "tags": s.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
        "added": s.created_at,
        "statistics": {
            "seasonCount": seasons.len(),
            "episodeFileCount": s.available_episode_count,
            "episodeCount": s.monitored_episode_count,
            "totalEpisodeCount": total_eps,
            "sizeOnDisk": s.total_size_bytes,
            "percentOfEpisodes": pct,
        },
    })
}

#[allow(clippy::too_many_arguments)]
async fn resolve_routed_target_placement(
    runtime: &AppRuntime,
    scope: ArrScope,
    media_type: MediaType,
    item: &MediaItemDetail,
    req_root: Option<&str>,
    folder_name: &str,
    quality_profile_id: Option<QualityProfileId>,
    tag_ids: &[TagId],
) -> Result<
    (
        LibraryId,
        RootFolderId,
        String,
        String,
        RoutingMode,
        Option<RoutingRuleId>,
    ),
    ArrError,
> {
    // Library-scoped endpoints (`/arr/library/{id}/api/v3/*`) always honor the explicit library
    // and pin the target so routing rules never override explicit library-scoped callers.
    if matches!(scope, ArrScope::Library(_)) {
        let (lib_id, rf_id, root_path) =
            resolve_scoped_root_folder(runtime, scope, media_type, req_root).await?;
        return Ok((
            lib_id,
            rf_id,
            root_path,
            "Default".to_string(),
            RoutingMode::Pinned,
            None,
        ));
    }

    let root_omitted = req_root.map(str::trim).is_none_or(str::is_empty);
    let genre_ids = item.genres.iter().map(|g| g.id).collect();
    if let Ok(eval_out) = runtime
        .routing
        .evaluate_for_context(EvaluateRoutingInput {
            stage: RoutingStage::Add,
            media_type,
            media_item_id: Some(item.id),
            moving_target_id: None,
            tag_ids: tag_ids.to_vec(),
            genre_ids,
            quality_profile_id,
            has_file: false,
            file_resolution: None,
            file_hdr_format: None,
            content_rating: item.content_rating.clone(),
            original_language: item.original_language.clone(),
            edition: None,
            proposed_folder_path: Some(folder_name.to_string()),
            proposed_label: None,
        })
        .await
        && eval_out.evaluation.matched_rule_id.is_some()
        && (root_omitted || eval_out.evaluation.apply_to_unified_arr)
        && let (Some(dest_lib_id), Some(dest_rf_id), Some(dest_rf_path)) = (
            eval_out.evaluation.target_library_id,
            eval_out.evaluation.target_root_folder_id,
            eval_out.target_root_folder_path,
        )
        && scope.allows_library(dest_lib_id, media_type)
    {
        let label = eval_out
            .resolved_label
            .unwrap_or_else(|| "Default".to_string());
        return Ok((
            dest_lib_id,
            dest_rf_id,
            dest_rf_path,
            label,
            RoutingMode::Auto,
            eval_out.evaluation.matched_rule_id,
        ));
    }

    let (lib_id, rf_id, root_path) =
        resolve_scoped_root_folder(runtime, scope, media_type, req_root).await?;
    Ok((
        lib_id,
        rf_id,
        root_path,
        "Default".to_string(),
        RoutingMode::Auto,
        None,
    ))
}

async fn resolve_scoped_root_folder(
    runtime: &AppRuntime,
    scope: ArrScope,
    wanted_media_type: MediaType,
    requested_root_path: Option<&str>,
) -> Result<(LibraryId, RootFolderId, String), ArrError> {
    let libs = runtime.libraries.list().await?;
    let matching_libs: Vec<LibraryView> = libs
        .into_iter()
        .filter(|l| {
            scope.allows_library(l.id, l.media_type)
                && match wanted_media_type {
                    MediaType::Movie => l.media_type == MediaType::Movie,
                    MediaType::Series | MediaType::Anime => {
                        matches!(l.media_type, MediaType::Series | MediaType::Anime)
                    }
                }
        })
        .collect();

    if let Some(req_path) = requested_root_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let norm_req = req_path.trim_end_matches('/');
        for l in &matching_libs {
            for rf in &l.root_folders {
                if rf.path.trim_end_matches('/') == norm_req {
                    return Ok((l.id, rf.id, rf.path.clone()));
                }
            }
        }
    }

    for l in &matching_libs {
        if let Some(rf) = l
            .root_folders
            .iter()
            .find(|r| r.is_default)
            .or_else(|| l.root_folders.first())
        {
            return Ok((l.id, rf.id, rf.path.clone()));
        }
    }

    Err(ArrError::bad_request(
        "No matching library root folder configured for this Arr scope",
    ))
}

async fn list_scoped_targets(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<marquee_core::VersionTargetSummary>, ArrError> {
    let filter = TargetListFilter {
        library_id: scope.library_id(),
        ..Default::default()
    };
    let mut all = Vec::new();
    let mut page_num = 1u64;
    loop {
        let page = runtime
            .targets
            .list_targets(
                filter.clone(),
                PageRequest {
                    page: Some(page_num),
                    page_size: Some(200),
                },
            )
            .await?;
        all.extend(page.items);
        if !page.has_more {
            break;
        }
        page_num += 1;
    }
    Ok(all)
}

// ---------------------------------------------------------------------------
// Movies (`/movie`, `/movie/{id}`, `/movie/lookup`, `/moviefile`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieListQuery {
    pub tmdb_id: Option<i32>,
}

pub async fn list_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<MovieListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let summaries = list_scoped_targets(&runtime, scope).await?;

    let mut out = Vec::new();
    for s in summaries {
        let item = runtime.catalog.get_item(s.media_item_id).await?;
        if item.media_type != MediaType::Movie {
            continue;
        }
        if let Some(tid) = q.tmdb_id
            && ext_id_int(&item, ExternalIdProvider::TmdbMovie) != Some(tid)
        {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        out.push(movie_to_arr_json(&detail, &item, &rf_map));
    }
    Ok(Json(Value::Array(out)))
}

fn parse_csv_i64_set(raw: Option<&str>) -> Option<HashSet<i64>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let set: HashSet<i64> = s
        .split(',')
        .filter_map(|p| p.trim().parse::<i64>().ok())
        .collect();
    (!set.is_empty()).then_some(set)
}

async fn load_scoped_target_and_item(
    runtime: &AppRuntime,
    scope: ArrScope,
    target_id: VersionTargetId,
    expect_movie: bool,
    label: &str,
) -> Result<(VersionTargetDetail, MediaItemDetail), ArrError> {
    let detail = runtime.targets.get_target(target_id).await?;
    let item = runtime.catalog.get_item(detail.summary.media_item_id).await?;
    let type_matches = if expect_movie {
        item.media_type == MediaType::Movie
    } else {
        matches!(item.media_type, MediaType::Series | MediaType::Anime)
    };
    if !type_matches || !scope.allows_library(detail.summary.library_id, item.media_type) {
        return Err(ArrError::not_found(format!(
            "{label} {} not found",
            target_id.as_i64()
        )));
    }
    Ok((detail, item))
}

fn delete_target_files_on_disk(detail: &VersionTargetDetail, rf_map: &HashMap<i64, String>) {
    let Some(root) = rf_map.get(&detail.summary.root_folder_id.as_i64()) else {
        return;
    };
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return;
    };
    let folder_abs = join_abs_path(root, &detail.summary.folder_path);
    for f in &detail.files {
        let full = join_abs_path(&folder_abs, &f.relative_path);
        let candidate = FsPath::new(&full);
        if let Ok(meta) = std::fs::symlink_metadata(candidate)
            && !meta.file_type().is_symlink()
            && meta.file_type().is_file()
            && let Ok(canon_file) = std::fs::canonicalize(candidate)
            && canon_file.starts_with(&canon_root)
        {
            let _ = std::fs::remove_file(&canon_file);
        }
    }
}

pub async fn get_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (detail, item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
            .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    Ok(Json(movie_to_arr_json(&detail, &item, &rf_map)))
}

pub async fn add_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Err(ArrError::bad_request("This Arr endpoint is not a Radarr/movie scope"));
    }

    let tmdb_id = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let imdb_id = body
        .get("imdbId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Movie 'title' is required"))?
        .to_string();
    let year = body
        .get("year")
        .and_then(Value::as_i64)
        .filter(|y| *y > 0)
        .and_then(|y| i32::try_from(y).ok());

    let mut external_ids = Vec::new();
    if let Some(tid) = tmdb_id.filter(|t| *t > 0) {
        external_ids.push((ExternalIdProvider::TmdbMovie, tid.to_string()));
    }
    if let Some(imdb) = imdb_id {
        external_ids.push((ExternalIdProvider::Imdb, imdb));
    }

    let item = runtime
        .catalog
        .upsert_movie(UpsertMovieInput {
            title: title.clone(),
            year,
            overview: body
                .get("overview")
                .and_then(Value::as_str)
                .map(str::to_string),
            status: body
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: body
                .get("runtime")
                .and_then(Value::as_i64)
                .filter(|r| *r > 0)
                .and_then(|r| i32::try_from(r).ok()),
            content_rating: None,
            original_language: None,
            collection_id: None,
            in_cinemas_date: None,
            digital_release_date: None,
            physical_release_date: None,
            external_ids,
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await?;

    let req_root = body.get("rootFolderPath").and_then(Value::as_str);

    let folder_name = body
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match year {
            Some(y) => format!("{title} ({y})"),
            None => title.clone(),
        });

    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .map(QualityProfileId::new);
    let monitored = body
        .get("monitored")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let minimum_availability = match body
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .unwrap_or("released")
        .to_ascii_lowercase()
        .as_str()
    {
        "announced" => MinimumAvailability::Announced,
        "incinemas" | "in_cinemas" => MinimumAvailability::InCinemas,
        _ => MinimumAvailability::Released,
    };
    let tag_ids: Vec<TagId> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default();

    let (lib_id, rf_id, root_path, target_label, routing_mode, routed_by_rule_id) =
        resolve_routed_target_placement(
            &runtime,
            scope,
            MediaType::Movie,
            &item,
            req_root,
            &folder_name,
            quality_profile_id,
            &tag_ids,
        )
        .await?;

    let detail = runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib_id,
                root_folder_id: rf_id,
                label: target_label,
                folder_path: folder_name,
                quality_profile_id,
                monitored,
                monitor_preset: MonitorPreset::All,
                edition: None,
                minimum_availability,
                use_season_folders: false,
                source_kind: SourceKind::ArrApi,
                tag_ids,
                inherit_library_defaults: quality_profile_id.is_none(),
            },
            routing_mode,
            routed_by_rule_id,
        )
        .await?;

    if body
        .get("addOptions")
        .and_then(|o| o.get("searchForMovie"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("arr_search:target:{}", detail.summary.id.as_i64())),
                priority: 5,
                payload: json!({
                    "arr_command": "MoviesSearch",
                    "arr_scope": "radarr",
                    "library_id": lib_id.as_i64(),
                    "target_id": detail.summary.id.as_i64(),
                }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await;
    }

    let mut rf_map = HashMap::new();
    rf_map.insert(rf_id.as_i64(), root_path);
    Ok((
        StatusCode::CREATED,
        Json(movie_to_arr_json(&detail, &item, &rf_map)),
    ))
}

pub async fn update_movie_by_path(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    update_movie_inner(state.0, scope.0, principal.0, id, body).await
}

pub async fn update_movie_from_body(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let id = body
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ArrError::bad_request("Missing movie 'id'"))?;
    update_movie_inner(state.0, scope.0, principal.0, id, body).await
}

async fn update_movie_inner(
    runtime: Arc<AppRuntime>,
    scope: ArrScope,
    principal: marquee_core::AuthPrincipal,
    id: i64,
    body: Value,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (_existing, _existing_item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
            .await?;

    let qp = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let monitored = body.get("monitored").and_then(Value::as_bool);
    let min_avail = body
        .get("minimumAvailability")
        .and_then(Value::as_str)
        .map(|s| match s.to_ascii_lowercase().as_str() {
            "announced" => MinimumAvailability::Announced,
            "incinemas" | "in_cinemas" => MinimumAvailability::InCinemas,
            _ => MinimumAvailability::Released,
        });
    let tag_ids = body.get("tags").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_i64)
            .map(TagId::new)
            .collect()
    });

    let updated = runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                quality_profile_id: qp,
                monitored,
                minimum_availability: min_avail,
                tag_ids,
                ..Default::default()
            },
        )
        .await?;
    let item = runtime
        .catalog
        .get_item(updated.summary.media_item_id)
        .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    Ok(Json(movie_to_arr_json(&updated, &item, &rf_map)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteMediaQuery {
    #[serde(default)]
    pub delete_files: bool,
    #[serde(default)]
    pub add_import_exclusion: bool,
    #[serde(default)]
    pub add_import_list_exclusion: bool,
}

pub async fn delete_movie(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Query(q): Query<DeleteMediaQuery>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let (existing, _) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), true, "Movie")
            .await?;
    if q.delete_files {
        let libs = runtime.libraries.list().await?;
        let rf_map = root_folder_path_map(&libs);
        delete_target_files_on_disk(&existing, &rf_map);
    }
    let add_excl = q.add_import_exclusion || q.add_import_list_exclusion;
    runtime
        .targets
        .delete_target(VersionTargetId::new(id), false, add_excl)
        .await?;
    Ok(StatusCode::OK)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LookupQuery {
    pub term: Option<String>,
    pub tmdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<i32>,
}

pub async fn lookup_movies(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (term, tmdb_from_term, imdb_from_term) = parse_lookup_term(q.term.as_deref());
    let hits = runtime
        .read_models
        .lookup_movies(
            term.as_deref(),
            q.tmdb_id.or(tmdb_from_term),
            q.imdb_id.as_deref().or(imdb_from_term.as_deref()),
        )
        .await?;
    let out: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            json!({
                "title": h.title,
                "year": h.year.unwrap_or(0),
                "overview": h.overview.unwrap_or_default(),
                "tmdbId": h.tmdb_id.unwrap_or(0),
                "imdbId": h.imdb_id,
                "images": h.poster_url.map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u })]).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

pub async fn lookup_movie_by_tmdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let tid = q
        .tmdb_id
        .ok_or_else(|| ArrError::bad_request("Missing tmdbId query parameter"))?;
    let hits = runtime
        .read_models
        .lookup_movies(None, Some(tid), None)
        .await?;
    let first = hits
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Movie with tmdbId={tid} not found")))?;
    Ok(Json(json!({
        "title": first.title,
        "year": first.year.unwrap_or(0),
        "overview": first.overview.unwrap_or_default(),
        "tmdbId": first.tmdb_id.unwrap_or(tid),
        "imdbId": first.imdb_id,
    })))
}

pub async fn lookup_movie_by_imdb(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let imdb = q
        .imdb_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ArrError::bad_request("Missing imdbId query parameter"))?;
    let hits = runtime
        .read_models
        .lookup_movies(None, None, Some(imdb))
        .await?;
    let first = hits
        .into_iter()
        .next()
        .ok_or_else(|| ArrError::not_found(format!("Movie with imdbId={imdb} not found")))?;
    Ok(Json(json!({
        "title": first.title,
        "year": first.year.unwrap_or(0),
        "overview": first.overview.unwrap_or_default(),
        "tmdbId": first.tmdb_id.unwrap_or(0),
        "imdbId": first.imdb_id.unwrap_or_else(|| imdb.to_string()),
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MovieFileListQuery {
    pub movie_id: Option<i64>,
    pub movie_file_ids: Option<String>,
}

pub async fn list_movie_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<MovieFileListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Movie) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let file_id_filter = parse_csv_i64_set(q.movie_file_ids.as_deref());

    let mut out = Vec::new();
    if let Some(mid) = q.movie_id {
        let (detail, _) =
            load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(mid), true, "Movie")
                .await?;
        let root = rf_map
            .get(&detail.summary.root_folder_id.as_i64())
            .cloned()
            .unwrap_or_default();
        let folder_abs = join_abs_path(&root, &detail.summary.folder_path);
        for f in &detail.files {
            if let Some(ref allow) = file_id_filter
                && !allow.contains(&f.id.as_i64())
            {
                continue;
            }
            out.push(movie_file_to_arr_json(
                f,
                detail.summary.id.as_i64(),
                &folder_abs,
            ));
        }
    } else {
        let movie_lib_ids: HashSet<i64> = libs
            .iter()
            .filter(|l| l.media_type == MediaType::Movie && scope.allows_library(l.id, l.media_type))
            .map(|l| l.id.as_i64())
            .collect();
        let summaries: Vec<_> = list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| movie_lib_ids.contains(&s.library_id.as_i64()))
            .collect();
        let tids: Vec<VersionTargetId> = summaries.iter().map(|s| s.id).collect();
        let files_map = runtime.targets.list_media_files_for_targets(&tids).await?;
        for s in summaries {
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            if let Some(files) = files_map.get(&s.id) {
                for f in files {
                    if let Some(ref allow) = file_id_filter
                        && !allow.contains(&f.id.as_i64())
                    {
                        continue;
                    }
                    out.push(movie_file_to_arr_json(f, s.id.as_i64(), &folder_abs));
                }
            }
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_movie_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let (target, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Movie file",
    )
    .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let root = rf_map
        .get(&target.summary.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root, &target.summary.folder_path);
    Ok(Json(movie_file_to_arr_json(
        &file,
        target.summary.id.as_i64(),
        &folder_abs,
    )))
}

pub async fn delete_movie_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        true,
        "Movie file",
    )
    .await?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

// ---------------------------------------------------------------------------
// Series, Episodes, Episode Files (`/series`, `/episode`, `/episodefile`)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeriesListQuery {
    pub tvdb_id: Option<i32>,
}

pub async fn list_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<SeriesListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let summaries = list_scoped_targets(&runtime, scope).await?;

    let mut out = Vec::new();
    for s in summaries {
        let item = runtime.catalog.get_item(s.media_item_id).await?;
        if !matches!(item.media_type, MediaType::Series | MediaType::Anime) {
            continue;
        }
        if let Some(tvdb) = q.tvdb_id
            && ext_id_int(&item, ExternalIdProvider::Tvdb) != Some(tvdb)
        {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        out.push(series_to_arr_json(&detail, &item, &rf_map));
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (detail, item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    Ok(Json(series_to_arr_json(&detail, &item, &rf_map)))
}

pub async fn add_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ArrError> {
    principal.require_permission("library.manage")?;
    if !scope.allows_media_type(MediaType::Series) {
        return Err(ArrError::bad_request(
            "This Arr endpoint is not a Sonarr/series scope",
        ));
    }

    let title = body
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ArrError::bad_request("Series 'title' is required"))?
        .to_string();
    let year = body
        .get("year")
        .and_then(Value::as_i64)
        .filter(|y| *y > 0)
        .and_then(|y| i32::try_from(y).ok());

    let series_type = match body
        .get("seriesType")
        .and_then(Value::as_str)
        .unwrap_or("standard")
        .to_ascii_lowercase()
        .as_str()
    {
        "anime" => SeriesType::Anime,
        "daily" => SeriesType::Daily,
        _ => SeriesType::Standard,
    };
    let media_type = if series_type == SeriesType::Anime {
        MediaType::Anime
    } else {
        MediaType::Series
    };

    let mut external_ids = Vec::new();
    if let Some(tvdb) = body
        .get("tvdbId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        external_ids.push((ExternalIdProvider::Tvdb, tvdb.to_string()));
    }
    if let Some(tmdb) = body
        .get("tmdbId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
    {
        external_ids.push((ExternalIdProvider::TmdbTv, tmdb.to_string()));
    }
    if let Some(imdb) = body
        .get("imdbId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        external_ids.push((ExternalIdProvider::Imdb, imdb.to_string()));
    }

    let item = runtime
        .catalog
        .upsert_series(UpsertSeriesInput {
            media_type,
            title: title.clone(),
            year,
            overview: body
                .get("overview")
                .and_then(Value::as_str)
                .map(str::to_string),
            status: body
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string),
            poster_url: None,
            backdrop_url: None,
            runtime_mins: body
                .get("runtime")
                .and_then(Value::as_i64)
                .filter(|r| *r > 0)
                .and_then(|r| i32::try_from(r).ok()),
            content_rating: None,
            original_language: None,
            series_type,
            broadcast_type: None,
            network_name: body
                .get("network")
                .and_then(Value::as_str)
                .map(str::to_string),
            episode_ordering: EpisodeOrdering::TmdbAired,
            tmdb_episode_group_id: None,
            external_ids,
            aliases: vec![],
            genres: vec![],
            synced_now: false,
        })
        .await?;

    let req_root = body.get("rootFolderPath").and_then(Value::as_str);

    let folder_name = body
        .get("folder")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| title.clone());

    let quality_profile_id = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .map(QualityProfileId::new);
    let monitored = body
        .get("monitored")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let use_season_folders = body
        .get("seasonFolder")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let tag_ids: Vec<TagId> = body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_i64)
                .map(TagId::new)
                .collect()
        })
        .unwrap_or_default();

    let monitor_preset = match body
        .get("addOptions")
        .and_then(|o| o.get("monitor"))
        .and_then(Value::as_str)
        .unwrap_or("all")
        .to_ascii_lowercase()
        .as_str()
    {
        "future" => MonitorPreset::Future,
        "missing" => MonitorPreset::Missing,
        "existing" => MonitorPreset::Existing,
        "firstseason" | "first_season" => MonitorPreset::FirstSeason,
        "latestseason" | "latest_season" => MonitorPreset::LatestSeason,
        "pilot" => MonitorPreset::Pilot,
        "none" => MonitorPreset::None,
        _ => MonitorPreset::All,
    };

    let (lib_id, rf_id, root_path, target_label, routing_mode, routed_by_rule_id) =
        resolve_routed_target_placement(
            &runtime,
            scope,
            media_type,
            &item,
            req_root,
            &folder_name,
            quality_profile_id,
            &tag_ids,
        )
        .await?;

    let mut detail = runtime
        .targets
        .create_target_with_routing(
            CreateVersionTargetInput {
                media_item_id: item.id,
                library_id: lib_id,
                root_folder_id: rf_id,
                label: target_label,
                folder_path: folder_name,
                quality_profile_id,
                monitored,
                monitor_preset,
                edition: None,
                minimum_availability: MinimumAvailability::Released,
                use_season_folders,
                source_kind: SourceKind::ArrApi,
                tag_ids,
                inherit_library_defaults: quality_profile_id.is_none(),
            },
            routing_mode,
            routed_by_rule_id,
        )
        .await?;

    if let Some(seasons_arr) = body.get("seasons").and_then(Value::as_array) {
        for s_val in seasons_arr {
            if let (Some(sn), Some(s_mon)) = (
                s_val
                    .get("seasonNumber")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok()),
                s_val.get("monitored").and_then(Value::as_bool),
            ) && let Ok(updated) = runtime
                .targets
                .set_season_monitoring(detail.summary.id, sn, s_mon)
                .await
            {
                detail = updated;
            }
        }
    }

    if body
        .get("addOptions")
        .and_then(|o| o.get("searchForMissingEpisodes"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let _ = runtime
            .jobs
            .enqueue(EnqueueJobRequest {
                kind: JOB_MISSING_UPGRADE_SWEEP.to_string(),
                queue_class: QueueClass::ExternalApi,
                dedup_key: Some(format!("arr_search:target:{}", detail.summary.id.as_i64())),
                priority: 5,
                payload: json!({
                    "arr_command": "SeriesSearch",
                    "arr_scope": "sonarr",
                    "library_id": lib_id.as_i64(),
                    "target_id": detail.summary.id.as_i64(),
                }),
                max_attempts: 1,
                created_by_user_id: Some(principal.user_id),
            })
            .await;
    }

    let mut rf_map = HashMap::new();
    rf_map.insert(rf_id.as_i64(), root_path);
    Ok((
        StatusCode::CREATED,
        Json(series_to_arr_json(&detail, &item, &rf_map)),
    ))
}

pub async fn update_series_by_path(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    ArrId(id): ArrId,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    update_series_inner(state.0, scope.0, principal.0, id, body).await
}

pub async fn update_series_from_body(
    state: State<Arc<AppRuntime>>,
    scope: ArrScopeExt,
    principal: ArrPrincipal,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ArrError> {
    let id = body
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| ArrError::bad_request("Missing series 'id'"))?;
    update_series_inner(state.0, scope.0, principal.0, id, body).await
}

async fn update_series_inner(
    runtime: Arc<AppRuntime>,
    scope: ArrScope,
    principal: marquee_core::AuthPrincipal,
    id: i64,
    body: Value,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    let (_existing, _existing_item) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;

    let qp = body
        .get("qualityProfileId")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .map(|v| Some(QualityProfileId::new(v)));
    let monitored = body.get("monitored").and_then(Value::as_bool);
    let use_season_folders = body.get("seasonFolder").and_then(Value::as_bool);
    let tag_ids = body.get("tags").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_i64)
            .map(TagId::new)
            .collect()
    });

    let updated = runtime
        .targets
        .update_target(
            VersionTargetId::new(id),
            UpdateVersionTargetInput {
                quality_profile_id: qp,
                monitored,
                use_season_folders,
                tag_ids,
                ..Default::default()
            },
        )
        .await?;
    let item = runtime
        .catalog
        .get_item(updated.summary.media_item_id)
        .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    Ok(Json(series_to_arr_json(&updated, &item, &rf_map)))
}

pub async fn delete_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
    Query(q): Query<DeleteMediaQuery>,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let (existing, _) =
        load_scoped_target_and_item(&runtime, scope, VersionTargetId::new(id), false, "Series")
            .await?;
    if q.delete_files {
        let libs = runtime.libraries.list().await?;
        let rf_map = root_folder_path_map(&libs);
        delete_target_files_on_disk(&existing, &rf_map);
    }
    let add_excl = q.add_import_exclusion || q.add_import_list_exclusion;
    runtime
        .targets
        .delete_target(VersionTargetId::new(id), false, add_excl)
        .await?;
    Ok(StatusCode::OK)
}

pub async fn lookup_series(
    State(runtime): State<Arc<AppRuntime>>,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<LookupQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let (term, id_from_term, imdb_from_term) = parse_lookup_term(q.term.as_deref());
    let tvdb_from_term = q
        .term
        .as_deref()
        .and_then(|t| t.strip_prefix("tvdb:").and_then(|v| v.trim().parse::<i32>().ok()));
    let hits = runtime
        .read_models
        .lookup_series(
            term.as_deref(),
            q.tvdb_id.or(tvdb_from_term),
            q.tmdb_id.or(id_from_term),
            q.imdb_id.as_deref().or(imdb_from_term.as_deref()),
        )
        .await?;
    let out: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            json!({
                "title": h.title,
                "year": h.year.unwrap_or(0),
                "overview": h.overview.unwrap_or_default(),
                "tvdbId": h.tvdb_id.unwrap_or(0),
                "tmdbId": h.tmdb_id.unwrap_or(0),
                "imdbId": h.imdb_id,
                "seriesType": if h.media_type == MediaType::Anime { "anime" } else { "standard" },
                "images": h.poster_url.map(|u| vec![json!({ "coverType": "poster", "remoteUrl": u })]).unwrap_or_default(),
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeListQuery {
    pub series_id: Option<i64>,
    pub season_number: Option<i32>,
    pub episode_ids: Option<String>,
}

fn format_target_episodes_arr(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    season_filter: Option<i32>,
    ep_id_filter: Option<&HashSet<i64>>,
) -> Vec<Value> {
    let mut ep_meta: HashMap<i64, &marquee_core::EpisodeView> = HashMap::new();
    for season in &item.seasons {
        for ep in &season.episodes {
            ep_meta.insert(ep.id.as_i64(), ep);
        }
    }
    let mut ep_to_file_id: HashMap<i64, i64> = HashMap::new();
    for f in &target.files {
        for eid in &f.episode_ids {
            ep_to_file_id.insert(eid.as_i64(), f.id.as_i64());
        }
    }
    let mut out = Vec::new();
    for tep in &target.episodes {
        if let Some(sn) = season_filter
            && tep.season_number != sn
        {
            continue;
        }
        if let Some(allow) = ep_id_filter
            && !allow.contains(&tep.episode_id.as_i64())
        {
            continue;
        }
        let meta = ep_meta.get(&tep.episode_id.as_i64()).copied();
        let file_id = ep_to_file_id
            .get(&tep.episode_id.as_i64())
            .copied()
            .unwrap_or(0);
        out.push(json!({
            "id": tep.episode_id.as_i64(),
            "seriesId": target.summary.id.as_i64(),
            "episodeFileId": file_id,
            "seasonNumber": tep.season_number,
            "episodeNumber": tep.episode_number,
            "absoluteEpisodeNumber": meta.and_then(|m| m.absolute_number),
            "title": meta.and_then(|m| m.title.clone()).unwrap_or_default(),
            "overview": meta.and_then(|m| m.overview.clone()).unwrap_or_default(),
            "airDate": meta.and_then(|m| m.air_date.clone()),
            "airDateUtc": meta.and_then(|m| m.air_timestamp),
            "hasFile": tep.has_file,
            "monitored": tep.monitored,
        }));
    }
    out
}

pub async fn list_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<EpisodeListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let Some(series_id) = q.series_id else {
        return Ok(Json(Value::Array(Vec::new())));
    };
    let (target, item) = load_scoped_target_and_item(
        &runtime,
        scope,
        VersionTargetId::new(series_id),
        false,
        "Series",
    )
    .await?;
    let ep_filter = parse_csv_i64_set(q.episode_ids.as_deref());
    let out = format_target_episodes_arr(&target, &item, q.season_number, ep_filter.as_ref());
    Ok(Json(Value::Array(out)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeMonitorBody {
    pub episode_ids: Vec<i64>,
    pub monitored: bool,
    pub series_id: Option<i64>,
}

pub async fn monitor_episodes(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Json(body): Json<EpisodeMonitorBody>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.manage")?;
    if body.episode_ids.len() > 500 {
        return Err(ArrError::bad_request(
            "episodeIds cannot exceed 500 entries",
        ));
    }
    let ep_ids: Vec<EpisodeId> = body.episode_ids.iter().copied().map(EpisodeId::new).collect();
    let ep_id_set: HashSet<i64> = body.episode_ids.iter().copied().collect();

    if let Some(sid) = body.series_id {
        let (target, item) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let updated = runtime
            .targets
            .set_episode_monitoring(target.summary.id, &ep_ids, body.monitored)
            .await?;
        let out = format_target_episodes_arr(&updated, &item, None, Some(&ep_id_set));
        return Ok(Json(Value::Array(out)));
    }

    // Without explicit seriesId, update matching episodic targets in scope that contain any of these episodes.
    let libs = runtime.libraries.list().await?;
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();
    let mut out = Vec::new();
    for s in list_scoped_targets(&runtime, scope).await? {
        if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        let matching: Vec<EpisodeId> = detail
            .episodes
            .iter()
            .filter(|e| ep_id_set.contains(&e.episode_id.as_i64()))
            .map(|e| e.episode_id)
            .collect();
        if !matching.is_empty() {
            let updated = runtime
                .targets
                .set_episode_monitoring(s.id, &matching, body.monitored)
                .await?;
            let item = runtime
                .catalog
                .get_item(updated.summary.media_item_id)
                .await?;
            out.extend(format_target_episodes_arr(
                &updated,
                &item,
                None,
                Some(&ep_id_set),
            ));
        }
    }
    Ok(Json(Value::Array(out)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpisodeFileListQuery {
    pub series_id: Option<i64>,
    pub episode_file_ids: Option<String>,
}

pub async fn list_episode_files(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    Query(q): Query<EpisodeFileListQuery>,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(Json(Value::Array(Vec::new())));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let file_id_filter = parse_csv_i64_set(q.episode_file_ids.as_deref());

    let mut out = Vec::new();
    if let Some(sid) = q.series_id {
        let (detail, _) = load_scoped_target_and_item(
            &runtime,
            scope,
            VersionTargetId::new(sid),
            false,
            "Series",
        )
        .await?;
        let root = rf_map
            .get(&detail.summary.root_folder_id.as_i64())
            .cloned()
            .unwrap_or_default();
        let folder_abs = join_abs_path(&root, &detail.summary.folder_path);
        let ep_season: HashMap<i64, i32> = detail
            .episodes
            .iter()
            .map(|e| (e.episode_id.as_i64(), e.season_number))
            .collect();
        for f in &detail.files {
            if let Some(ref allow) = file_id_filter
                && !allow.contains(&f.id.as_i64())
            {
                continue;
            }
            let season_num = f
                .episode_ids
                .first()
                .and_then(|eid| ep_season.get(&eid.as_i64()).copied())
                .unwrap_or(1);
            out.push(episode_file_to_arr_json(
                f,
                detail.summary.id.as_i64(),
                season_num,
                &folder_abs,
            ));
        }
    } else {
        let episodic_lib_ids: HashSet<i64> = libs
            .iter()
            .filter(|l| {
                matches!(l.media_type, MediaType::Series | MediaType::Anime)
                    && scope.allows_library(l.id, l.media_type)
            })
            .map(|l| l.id.as_i64())
            .collect();
        let summaries: Vec<_> = list_scoped_targets(&runtime, scope)
            .await?
            .into_iter()
            .filter(|s| episodic_lib_ids.contains(&s.library_id.as_i64()))
            .collect();
        let tids: Vec<VersionTargetId> = summaries.iter().map(|s| s.id).collect();
        let files_map = runtime.targets.list_media_files_for_targets(&tids).await?;
        for s in summaries {
            let root = rf_map
                .get(&s.root_folder_id.as_i64())
                .cloned()
                .unwrap_or_default();
            let folder_abs = join_abs_path(&root, &s.folder_path);
            if let Some(files) = files_map.get(&s.id) {
                for f in files {
                    if let Some(ref allow) = file_id_filter
                        && !allow.contains(&f.id.as_i64())
                    {
                        continue;
                    }
                    out.push(episode_file_to_arr_json(f, s.id.as_i64(), 1, &folder_abs));
                }
            }
        }
    }
    Ok(Json(Value::Array(out)))
}

pub async fn get_episode_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<Json<Value>, ArrError> {
    principal.require_permission("library.view")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let (target, _) = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Episode file",
    )
    .await?;
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let root = rf_map
        .get(&target.summary.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root, &target.summary.folder_path);
    let season_num = file
        .episode_ids
        .first()
        .and_then(|eid| {
            target
                .episodes
                .iter()
                .find(|e| e.episode_id == *eid)
                .map(|e| e.season_number)
        })
        .unwrap_or(1);
    Ok(Json(episode_file_to_arr_json(
        &file,
        target.summary.id.as_i64(),
        season_num,
        &folder_abs,
    )))
}

pub async fn delete_episode_file(
    State(runtime): State<Arc<AppRuntime>>,
    ArrScopeExt(scope): ArrScopeExt,
    ArrPrincipal(principal): ArrPrincipal,
    ArrId(id): ArrId,
) -> Result<StatusCode, ArrError> {
    principal.require_permission("library.delete")?;
    let file = runtime
        .targets
        .get_media_file(MediaFileId::new(id))
        .await?;
    let _ = load_scoped_target_and_item(
        &runtime,
        scope,
        file.version_target_id,
        false,
        "Episode file",
    )
    .await?;
    runtime
        .targets
        .remove_media_file(MediaFileId::new(id))
        .await?;
    Ok(StatusCode::OK)
}

fn parse_lookup_term(term: Option<&str>) -> (Option<String>, Option<i32>, Option<String>) {
    let Some(raw) = term.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None, None);
    };
    if let Some(rest) = raw.strip_prefix("tmdb:")
        && let Ok(id) = rest.trim().parse::<i32>()
    {
        return (None, Some(id), None);
    }
    if let Some(rest) = raw.strip_prefix("imdb:") {
        return (None, None, Some(rest.trim().to_string()));
    }
    if raw.starts_with("tt") && raw[2..].chars().all(|c| c.is_ascii_digit()) {
        return (None, None, Some(raw.to_string()));
    }
    (Some(raw.to_string()), None, None)
}
