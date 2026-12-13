mod episodes;
mod files;
mod lookup;
mod movies;
mod series;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path as FsPath;

use serde::Deserialize;
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, EvaluateRoutingInput, LibraryView, MediaFileView, MediaItemDetail, PageRequest,
    TargetListFilter, VersionTargetDetail,
};
use marquee_domain::{
    ExternalIdProvider, LibraryId, MediaType, MinimumAvailability, QualityProfileId, RootFolderId,
    RoutingMode, RoutingRuleId, RoutingStage, TagId, VersionTargetId,
};

use crate::quality::canonical_quality_id;
use crate::{ArrError, ArrScope};

pub use episodes::{list_episodes, monitor_episodes};
pub use files::{
    delete_episode_file, delete_movie_file, get_episode_file, get_movie_file, list_episode_files,
    list_movie_files,
};
pub use lookup::{lookup_movie_by_imdb, lookup_movie_by_tmdb, lookup_movies, lookup_series};
pub use movies::{
    add_movie, delete_movie, get_movie, list_movies, update_movie_by_path, update_movie_from_body,
};
pub use series::{
    add_series, delete_series, get_series, list_series, update_series_by_path,
    update_series_from_body,
};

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

pub(crate) fn ext_id_int(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<i32> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .and_then(|e| e.external_id.parse::<i32>().ok())
}

pub(crate) fn ext_id_str(item: &MediaItemDetail, provider: ExternalIdProvider) -> Option<String> {
    item.external_ids
        .iter()
        .find(|e| e.provider == provider)
        .map(|e| e.external_id.clone())
}

pub(crate) fn root_folder_path_map(libs: &[LibraryView]) -> HashMap<i64, String> {
    let mut map = HashMap::new();
    for l in libs {
        for rf in &l.root_folders {
            map.insert(rf.id.as_i64(), rf.path.clone());
        }
    }
    map
}

pub(crate) fn join_abs_path(root: &str, rel: &str) -> String {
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

pub(crate) fn arr_quality_payload(tier: Option<&str>) -> Value {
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

pub(crate) fn movie_file_to_arr_json(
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

pub(crate) fn episode_file_to_arr_json(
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

pub(crate) fn movie_to_arr_json(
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

pub(crate) fn series_to_arr_json(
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

    // Aggregate per-season stats including disk usage from target files
    let mut ep_to_season: HashMap<i64, i32> = HashMap::with_capacity(target.episodes.len());
    let mut season_stats: BTreeMap<i32, (i32, i32, i32, bool, i64)> = BTreeMap::new();
    for ep in &target.episodes {
        ep_to_season.insert(ep.episode_id.as_i64(), ep.season_number);
        let entry = season_stats
            .entry(ep.season_number)
            .or_insert((0, 0, 0, false, 0));
        entry.0 += 1; // total
        if ep.monitored {
            entry.1 += 1; // monitored
            entry.3 = true;
        }
        if ep.has_file {
            entry.2 += 1; // file count
        }
    }
    for f in &target.files {
        if let Some(sn) = f
            .episode_ids
            .first()
            .and_then(|eid| ep_to_season.get(&eid.as_i64()).copied())
            && let Some(entry) = season_stats.get_mut(&sn)
        {
            entry.4 = entry.4.saturating_add(f.size_bytes);
        }
    }

    let seasons: Vec<Value> = season_stats
        .into_iter()
        .map(|(sn, (total, mon, files, any_mon, size_bytes))| {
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
                    "sizeOnDisk": size_bytes,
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
pub(crate) async fn resolve_routed_target_placement(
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

pub(crate) async fn list_scoped_targets(
    runtime: &AppRuntime,
    scope: ArrScope,
) -> Result<Vec<marquee_core::VersionTargetSummary>, ArrError> {
    list_targets_with_filter(
        runtime,
        TargetListFilter {
            library_id: scope.library_id(),
            ..Default::default()
        },
    )
    .await
}

pub(crate) async fn list_targets_with_filter(
    runtime: &AppRuntime,
    filter: TargetListFilter,
) -> Result<Vec<marquee_core::VersionTargetSummary>, ArrError> {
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

pub(crate) fn parse_csv_i64_set(raw: Option<&str>) -> Option<HashSet<i64>> {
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

pub(crate) async fn load_scoped_target_and_item(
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
