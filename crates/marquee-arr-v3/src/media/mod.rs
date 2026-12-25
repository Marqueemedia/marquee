//! Arr v3 media resource bridge (`/movie`, `/series`, `/episode`, `/moviefile`, `/episodefile`, `*/lookup`).
//!
//! Owns shared Arr JSON serialization (`movie_to_arr_json`, `series_to_arr_json`, file/media-info
//! mappers), scoped target lookups, and root-folder/routing resolution helpers for `media/*` submodules.
//! Does *not* own catalog persistence or filesystem scanning (`marquee-core::catalog` / `targets`).
//! Invariant: every submodule enforces `ArrScope` boundaries and delegates strictly to `marquee-core`.

mod episodes;
mod files;
mod lookup;
mod movies;
mod series;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path as FsPath;

use chrono::{NaiveDate, Utc};
use serde_json::{Value, json};

use marquee_core::{
    AppRuntime, EvaluateRoutingInput, LibraryView, MediaFileView, MediaItemDetail, PageRequest,
    TargetListFilter, VersionTargetDetail,
};
use marquee_domain::parser::strip_known_extension;
use marquee_domain::quality::normalize_language_code_or_name;
use marquee_domain::{
    EpisodeId, ExternalIdProvider, LibraryId, MediaType, MinimumAvailability, QualityProfileId,
    RootFolderId, RoutingMode, RoutingRuleId, RoutingStage, TagId, VersionTargetId,
};

use crate::quality::quality_object_json;
use crate::{ArrError, ArrScope};

pub(crate) use episodes::format_single_episode_arr;
pub use episodes::{get_episode, list_episodes, monitor_episodes, update_episode};
pub use files::{
    delete_episode_file, delete_movie_file, get_episode_file, get_movie_file, list_episode_files,
    list_movie_files,
};
pub use lookup::{lookup_movie_by_imdb, lookup_movie_by_tmdb, lookup_movies, lookup_series};
pub use movies::{
    add_movie, bulk_delete_movies, bulk_edit_movies, delete_movie, get_movie, list_movies,
    update_movie_by_path, update_movie_from_body,
};
pub use series::{
    add_series, bulk_delete_series, bulk_edit_series, delete_series, get_series, list_series,
    update_series_by_path, update_series_from_body,
};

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
        "quality": quality_object_json(name),
        "revision": {
            "version": 1,
            "real": 0,
            "isRepack": false,
        }
    })
}

pub(crate) fn make_clean_title(title: &str) -> String {
    title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Converts a date-only string (`YYYY-MM-DD`) or ISO-8601 datetime into an ISO-8601 UTC timestamp
/// expected by Radarr/Sonarr v3 clients (e.g. `2024-03-01T00:00:00Z`).
pub(crate) fn format_arr_utc_datetime(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('T') {
        return Some(trimmed.to_string());
    }
    if let Some(date_part) = trimmed.get(..10)
        && NaiveDate::parse_from_str(date_part, "%Y-%m-%d").is_ok()
    {
        return Some(format!("{date_part}T00:00:00Z"));
    }
    None
}

/// Parses Marquee's string audio channel layout (e.g. `"5.1"`, `"7.1"`, `"2.0"`, `"6"`, `""`) into
/// the numeric `double` (`audioChannels`) required by Radarr/Sonarr v3 `MediaInfoResource`.
pub(crate) fn parse_audio_channels_f64(raw: Option<&str>) -> f64 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    if let Ok(v) = s.parse::<f64>()
        && v.is_finite()
        && v >= 0.0
    {
        return match s {
            "6" => 5.1,
            "8" => 7.1,
            _ => v,
        };
    }
    let lowered = s.to_ascii_lowercase();
    if lowered.contains("7.1") {
        7.1
    } else if lowered.contains("5.1") {
        5.1
    } else if lowered.contains("2.0") || lowered.contains("stereo") {
        2.0
    } else if lowered.contains("mono") || lowered.contains("1.0") {
        1.0
    } else {
        0.0
    }
}

pub(crate) fn arr_images_json(poster_url: Option<&str>, backdrop_url: Option<&str>) -> Vec<Value> {
    let mut images = Vec::new();
    if let Some(u) = poster_url.map(str::trim).filter(|s| !s.is_empty()) {
        images.push(json!({ "coverType": "poster", "remoteUrl": u, "url": u }));
    }
    if let Some(u) = backdrop_url.map(str::trim).filter(|s| !s.is_empty()) {
        images.push(json!({ "coverType": "fanart", "remoteUrl": u, "url": u }));
    }
    images
}

pub(crate) fn arr_original_language(raw: Option<&str>) -> Value {
    if let Some(token) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        let canonical = normalize_language_code_or_name(token).unwrap_or(token);
        if let Some((id, name)) = crate::system::LANGUAGES
            .iter()
            .find(|(_, lname)| lname.eq_ignore_ascii_case(canonical))
        {
            return json!({ "id": id, "name": name });
        }
    }
    json!({ "id": 1, "name": "English" })
}

pub(crate) async fn load_target_detail_and_item_map(
    runtime: &AppRuntime,
    target_ids: impl IntoIterator<Item = VersionTargetId>,
) -> Result<(HashMap<i64, (VersionTargetDetail, MediaItemDetail)>, HashMap<i64, String>), ArrError> {
    let unique_ids: HashSet<VersionTargetId> = target_ids.into_iter().collect();
    if unique_ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let mut item_cache: HashMap<i64, MediaItemDetail> = HashMap::new();
    let mut out = HashMap::with_capacity(unique_ids.len());

    for tid in unique_ids {
        let detail = match runtime.targets.get_target(tid).await {
            Ok(d) => d,
            Err(marquee_core::CoreError::NotFound(_)) => continue,
            Err(err) => return Err(err.into()),
        };
        let item_id = detail.summary.media_item_id;
        let item = if let Some(cached) = item_cache.get(&item_id.as_i64()) {
            cached.clone()
        } else {
            match runtime.catalog.get_item(item_id).await {
                Ok(it) => {
                    item_cache.insert(item_id.as_i64(), it.clone());
                    it
                }
                Err(marquee_core::CoreError::NotFound(_)) => continue,
                Err(err) => return Err(err.into()),
            }
        };
        out.insert(tid.as_i64(), (detail, item));
    }
    Ok((out, rf_map))
}

pub(crate) fn make_title_slug(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    slug.trim_end_matches('-').to_string()
}

pub(crate) fn normalize_radarr_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "released" => "released",
        "in cinemas" | "in_cinemas" | "incinemas" | "in production" => "inCinemas",
        "announced" | "planned" | "rumored" | "post production" | "upcoming" => "announced",
        "deleted" | "canceled" | "cancelled" => "deleted",
        _ => "tba",
    }
}

pub(crate) fn normalize_sonarr_status(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ended" | "canceled" | "cancelled" => "ended",
        "upcoming" | "planned" | "announced" | "rumored" | "tba" => "upcoming",
        "deleted" => "deleted",
        _ => "continuing",
    }
}

fn parse_iso_date(raw: Option<&str>) -> Option<NaiveDate> {
    let s = raw?.trim();
    let date_part = s.get(..10)?;
    NaiveDate::parse_from_str(date_part, "%Y-%m-%d").ok()
}

fn compute_movie_is_available(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    normalized_status: &str,
) -> bool {
    if target.summary.file_count > 0 {
        return true;
    }
    let today = Utc::now().date_naive();
    let in_cinemas = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.in_cinemas_date.as_deref()),
    );
    let digital = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.digital_release_date.as_deref()),
    );
    let physical = parse_iso_date(
        item.movie_details
            .as_ref()
            .and_then(|d| d.physical_release_date.as_deref()),
    );
    let earliest_release = match (digital, physical) {
        (Some(d), Some(p)) => Some(d.min(p)),
        (Some(d), None) => Some(d),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    };

    match target.summary.minimum_availability {
        MinimumAvailability::Announced => true,
        MinimumAvailability::InCinemas => {
            if let Some(dt) = in_cinemas.or(earliest_release) {
                dt <= today
            } else {
                matches!(normalized_status, "inCinemas" | "released")
            }
        }
        MinimumAvailability::Released => {
            if let Some(dt) = earliest_release {
                dt <= today
            } else {
                normalized_status == "released"
            }
        }
    }
}

fn split_language_tokens(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in s.split([',', '/', ';', '|']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub(crate) fn arr_languages_from_audio(raw: Option<&str>) -> Vec<Value> {
    let mut seen_ids = HashSet::new();
    let mut out = Vec::new();
    for token in split_language_tokens(raw) {
        let canonical = normalize_language_code_or_name(&token).unwrap_or(token.as_str());
        if let Some((id, name)) = crate::system::LANGUAGES
            .iter()
            .find(|(_, lname)| lname.eq_ignore_ascii_case(canonical))
            && seen_ids.insert(*id)
        {
            out.push(json!({ "id": id, "name": name }));
        }
    }
    if out.is_empty() {
        out.push(json!({ "id": 1, "name": "English" }));
    }
    out
}

pub(crate) fn format_media_info_languages(raw: Option<&str>) -> String {
    split_language_tokens(raw).join("/")
}

pub(crate) fn movie_file_to_arr_json(
    file: &MediaFileView,
    target_id: i64,
    folder_abs: &str,
) -> Value {
    let full_path = join_abs_path(folder_abs, &file.relative_path);
    let original_path = file.original_filename.clone().unwrap_or_default();
    let scene_name = file
        .original_filename
        .as_deref()
        .map(strip_known_extension)
        .unwrap_or_default()
        .to_string();
    json!({
        "id": file.id.as_i64(),
        "movieId": target_id,
        "relativePath": file.relative_path,
        "path": full_path,
        "size": file.size_bytes,
        "dateAdded": file.discovered_at,
        "sceneName": scene_name,
        "originalFilePath": original_path,
        "releaseGroup": file.release_group.clone().unwrap_or_default(),
        "edition": file.edition.clone().unwrap_or_default(),
        "quality": arr_quality_payload(file.quality_tier.as_deref()),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "languages": arr_languages_from_audio(file.audio_languages.as_deref()),
        "mediaInfo": {
            "audioBitrate": 0,
            "audioChannels": parse_audio_channels_f64(file.audio_channels.as_deref()),
            "audioCodec": file.audio_codec.clone().unwrap_or_default(),
            "audioLanguages": format_media_info_languages(file.audio_languages.as_deref()),
            "audioStreamCount": 1,
            "videoBitDepth": 8,
            "videoBitrate": 0,
            "videoCodec": file.video_codec.clone().unwrap_or_default(),
            "videoFps": 0.0,
            "videoDynamicRange": file.hdr_format.clone().unwrap_or_default(),
            "videoDynamicRangeType": file.hdr_format.clone().unwrap_or_default(),
            "resolution": file.resolution.clone().unwrap_or_default(),
            "runTime": "",
            "scanType": "Progressive",
            "subtitles": format_media_info_languages(file.subtitle_languages.as_deref()),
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
    let original_path = file.original_filename.clone().unwrap_or_default();
    let scene_name = file
        .original_filename
        .as_deref()
        .map(strip_known_extension)
        .unwrap_or_default()
        .to_string();
    json!({
        "id": file.id.as_i64(),
        "seriesId": target_id,
        "seasonNumber": season_number,
        "relativePath": file.relative_path,
        "path": full_path,
        "size": file.size_bytes,
        "dateAdded": file.discovered_at,
        "sceneName": scene_name,
        "originalFilePath": original_path,
        "releaseGroup": file.release_group.clone().unwrap_or_default(),
        "quality": arr_quality_payload(file.quality_tier.as_deref()),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "languages": arr_languages_from_audio(file.audio_languages.as_deref()),
        "mediaInfo": {
            "audioBitrate": 0,
            "audioChannels": parse_audio_channels_f64(file.audio_channels.as_deref()),
            "audioCodec": file.audio_codec.clone().unwrap_or_default(),
            "audioLanguages": format_media_info_languages(file.audio_languages.as_deref()),
            "audioStreamCount": 1,
            "videoBitDepth": 8,
            "videoBitrate": 0,
            "videoCodec": file.video_codec.clone().unwrap_or_default(),
            "videoFps": 0.0,
            "videoDynamicRange": file.hdr_format.clone().unwrap_or_default(),
            "videoDynamicRangeType": file.hdr_format.clone().unwrap_or_default(),
            "resolution": file.resolution.clone().unwrap_or_default(),
            "runTime": "",
            "scanType": "Progressive",
            "subtitles": format_media_info_languages(file.subtitle_languages.as_deref()),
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
    let images = arr_images_json(item.poster_url.as_deref(), item.backdrop_url.as_deref());
    let norm_status = normalize_radarr_status(&item.status);
    let is_available = compute_movie_is_available(target, item, norm_status);
    let release_groups: Vec<String> = target
        .files
        .iter()
        .filter_map(|f| f.release_group.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();

    let mut obj = json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "originalTitle": item.title,
        "originalLanguage": arr_original_language(item.original_language.as_deref()),
        "alternateTitles": [],
        "sortTitle": item.sort_title,
        "cleanTitle": make_clean_title(&item.title),
        "titleSlug": make_title_slug(&item.title),
        "sizeOnDisk": s.total_size_bytes,
        "status": norm_status,
        "overview": item.overview.clone().unwrap_or_default(),
        "images": images,
        "year": item.year.unwrap_or(0),
        "hasFile": s.file_count > 0,
        "movieFileId": target.files.first().map(|f| f.id.as_i64()).unwrap_or(0),
        "path": folder_abs,
        "folderName": folder_abs,
        "rootFolderPath": root_path,
        "qualityProfileId": s.quality_profile_id.map(|p| p.as_i64()).unwrap_or(0),
        "monitored": s.monitored,
        "minimumAvailability": min_avail,
        "isAvailable": is_available,
        "runtime": item.runtime_mins.unwrap_or(0),
        "imdbId": ext_id_str(item, ExternalIdProvider::Imdb).unwrap_or_default(),
        "tmdbId": ext_id_int(item, ExternalIdProvider::TmdbMovie).unwrap_or(0),
        "certification": item.content_rating.clone().unwrap_or_default(),
        "studio": "",
        "youTubeTrailerId": "",
        "popularity": 0.0,
        "ratings": {
            "imdb": {
                "votes": item.imdb_votes.unwrap_or(0),
                "value": item.imdb_rating.unwrap_or(0.0),
                "type": "user",
            },
            "tmdb": {
                "votes": item.tmdb_votes.unwrap_or(0),
                "value": item.tmdb_rating.unwrap_or(0.0),
                "type": "user",
            },
        },
        "genres": item.genres.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "tags": s.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
        "added": s.created_at,
        "statistics": {
            "movieFileCount": s.file_count,
            "sizeOnDisk": s.total_size_bytes,
            "releaseGroups": release_groups,
        },
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(mf) = primary_file {
            map.insert("movieFile".to_string(), mf);
        }
        if let Some(dt) = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.in_cinemas_date.as_deref()),
        ) {
            map.insert("inCinemas".to_string(), json!(dt));
        }
        if let Some(dt) = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.digital_release_date.as_deref()),
        ) {
            map.insert("digitalRelease".to_string(), json!(dt));
        }
        if let Some(dt) = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.physical_release_date.as_deref()),
        ) {
            map.insert("physicalRelease".to_string(), json!(dt));
        }
    }
    obj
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

    let regular_season_count = season_stats.keys().filter(|&&sn| sn > 0).count();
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
    let images = arr_images_json(item.poster_url.as_deref(), item.backdrop_url.as_deref());
    let total_eps = target.episodes.len() as i32;
    let pct = if total_eps > 0 {
        (f64::from(s.available_episode_count) / f64::from(total_eps)) * 100.0
    } else {
        0.0
    };
    let norm_status = normalize_sonarr_status(&item.status);
    let now_utc = Utc::now();
    let mut first_aired: Option<chrono::DateTime<Utc>> = None;
    let mut last_aired: Option<chrono::DateTime<Utc>> = None;
    let mut prev_airing: Option<chrono::DateTime<Utc>> = None;
    let mut next_airing: Option<chrono::DateTime<Utc>> = None;
    for season in &item.seasons {
        if season.season_number <= 0 {
            continue;
        }
        for ep in &season.episodes {
            let dt = ep.air_timestamp.or_else(|| {
                parse_iso_date(ep.air_date.as_deref())
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|ndt| chrono::DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
            });
            if let Some(dt) = dt {
                first_aired = Some(first_aired.map_or(dt, |cur| cur.min(dt)));
                last_aired = Some(last_aired.map_or(dt, |cur| cur.max(dt)));
                if dt <= now_utc {
                    prev_airing = Some(prev_airing.map_or(dt, |cur| cur.max(dt)));
                } else {
                    next_airing = Some(next_airing.map_or(dt, |cur| cur.min(dt)));
                }
            }
        }
    }

    let mut obj = json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "alternateTitles": [],
        "sortTitle": item.sort_title,
        "cleanTitle": make_clean_title(&item.title),
        "titleSlug": make_title_slug(&item.title),
        "status": norm_status,
        "ended": norm_status == "ended",
        "overview": item.overview.clone().unwrap_or_default(),
        "network": item.series_details.as_ref().and_then(|d| d.network_name.clone()).unwrap_or_default(),
        "airTime": "",
        "images": images,
        "originalLanguage": arr_original_language(item.original_language.as_deref()),
        "seasons": seasons,
        "year": item.year.unwrap_or(0),
        "path": folder_abs,
        "rootFolderPath": root_path,
        "qualityProfileId": s.quality_profile_id.map(|p| p.as_i64()).unwrap_or(0),
        "languageProfileId": 1,
        "seasonFolder": s.use_season_folders,
        "monitored": s.monitored,
        "monitorNewItems": s.monitor_new_items.as_str(),
        "useSceneNumbering": false,
        "runtime": item.runtime_mins.unwrap_or(0),
        "tvdbId": ext_id_int(item, ExternalIdProvider::Tvdb).unwrap_or(0),
        "tmdbId": ext_id_int(item, ExternalIdProvider::TmdbTv).unwrap_or(0),
        "tvMazeId": ext_id_int(item, ExternalIdProvider::Tvmaze).unwrap_or(0),
        "imdbId": ext_id_str(item, ExternalIdProvider::Imdb).unwrap_or_default(),
        "certification": item.content_rating.clone().unwrap_or_default(),
        "ratings": {
            "votes": item.imdb_votes.or(item.tmdb_votes).unwrap_or(0),
            "value": item.imdb_rating.or(item.tmdb_rating).unwrap_or(0.0),
        },
        "seriesType": series_type,
        "genres": item.genres.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "tags": s.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
        "added": s.created_at,
        "statistics": {
            "seasonCount": regular_season_count,
            "episodeFileCount": s.available_episode_count,
            "episodeCount": s.monitored_episode_count,
            "totalEpisodeCount": total_eps,
            "sizeOnDisk": s.total_size_bytes,
            "percentOfEpisodes": pct,
        },
    });
    if let Some(map) = obj.as_object_mut() {
        if let Some(dt) = first_aired {
            map.insert("firstAired".to_string(), json!(dt));
        }
        if let Some(dt) = last_aired {
            map.insert("lastAired".to_string(), json!(dt));
        }
        if let Some(dt) = prev_airing {
            map.insert("previousAiring".to_string(), json!(dt));
        }
        if let Some(dt) = next_airing {
            map.insert("nextAiring".to_string(), json!(dt));
        }
    }
    obj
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

pub(super) async fn resolve_scoped_root_folder(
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

    for l in matching_libs
        .iter()
        .filter(|l| l.media_type == wanted_media_type)
        .chain(
            matching_libs
                .iter()
                .filter(|l| l.media_type != wanted_media_type),
        )
    {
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

/// Match the longest configured root folder prefix in `scope` against an Arr `path` field
/// (used when `rootFolderPath` is omitted on `POST /movie` or `POST /series`).
pub(crate) async fn derive_root_and_folder_from_path(
    runtime: &AppRuntime,
    scope: ArrScope,
    wanted_media_type: MediaType,
    raw_path: &str,
) -> Result<Option<(String, String)>, ArrError> {
    let trimmed = raw_path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    let libs = runtime.libraries.list().await?;
    let mut best: Option<(usize, String, String)> = None;
    for l in &libs {
        let type_matches = match wanted_media_type {
            MediaType::Movie => l.media_type == MediaType::Movie,
            MediaType::Series | MediaType::Anime => {
                matches!(l.media_type, MediaType::Series | MediaType::Anime)
            }
        };
        if !type_matches || !scope.allows_library(l.id, l.media_type) {
            continue;
        }
        for rf in &l.root_folders {
            let norm_root = rf.path.trim().trim_end_matches('/');
            if norm_root.is_empty() {
                continue;
            }
            let remainder = if trimmed == norm_root {
                Some("")
            } else if let Some(rest) = trimmed.strip_prefix(norm_root) {
                rest.strip_prefix('/')
            } else {
                None
            };
            if let Some(rel) = remainder {
                let len = norm_root.len();
                if best.as_ref().is_none_or(|(best_len, _, _)| len > *best_len) {
                    best = Some((len, rf.path.clone(), rel.trim_matches('/').to_string()));
                }
            }
        }
    }
    Ok(best.map(|(_, root, folder)| (root, folder)))
}

pub(crate) async fn resolve_exact_scoped_root_folder(
    runtime: &AppRuntime,
    scope: ArrScope,
    wanted_media_type: MediaType,
    requested_root_path: &str,
) -> Result<Option<(LibraryId, RootFolderId, String)>, ArrError> {
    let norm_req = requested_root_path.trim().trim_end_matches('/');
    if norm_req.is_empty() {
        return Ok(None);
    }
    let libs = runtime.libraries.list().await?;
    for l in libs {
        let type_matches = match wanted_media_type {
            MediaType::Movie => l.media_type == MediaType::Movie,
            MediaType::Series | MediaType::Anime => {
                matches!(l.media_type, MediaType::Series | MediaType::Anime)
            }
        };
        if !type_matches || !scope.allows_library(l.id, l.media_type) {
            continue;
        }
        for rf in l.root_folders {
            if rf.path.trim().trim_end_matches('/') == norm_req {
                return Ok(Some((l.id, rf.id, rf.path)));
            }
        }
    }
    Ok(None)
}

pub(crate) async fn find_scoped_episode_target(
    runtime: &AppRuntime,
    scope: ArrScope,
    episode_id: EpisodeId,
) -> Result<Option<(VersionTargetDetail, MediaItemDetail, i32, i32)>, ArrError> {
    if !scope.allows_media_type(MediaType::Series) {
        return Ok(None);
    }
    let libs = runtime.libraries.list().await?;
    let episodic_lib_ids: HashSet<i64> = libs
        .iter()
        .filter(|l| {
            matches!(l.media_type, MediaType::Series | MediaType::Anime)
                && scope.allows_library(l.id, l.media_type)
        })
        .map(|l| l.id.as_i64())
        .collect();
    for s in list_scoped_targets(runtime, scope).await? {
        if !episodic_lib_ids.contains(&s.library_id.as_i64()) {
            continue;
        }
        let detail = runtime.targets.get_target(s.id).await?;
        if let Some((sn, en)) = detail
            .episodes
            .iter()
            .find(|e| e.episode_id == episode_id)
            .map(|tep| (tep.season_number, tep.episode_number))
        {
            let item = runtime.catalog.get_item(detail.summary.media_item_id).await?;
            return Ok(Some((detail, item, sn, en)));
        }
    }
    Ok(None)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_normalization_matches_radarr_and_sonarr_enums() {
        assert_eq!(normalize_radarr_status("Released"), "released");
        assert_eq!(normalize_radarr_status("In Production"), "inCinemas");
        assert_eq!(normalize_radarr_status("Post Production"), "announced");
        assert_eq!(normalize_radarr_status("Planned"), "announced");
        assert_eq!(normalize_radarr_status("Canceled"), "deleted");
        assert_eq!(normalize_radarr_status("unknown"), "tba");

        assert_eq!(normalize_sonarr_status("Returning Series"), "continuing");
        assert_eq!(normalize_sonarr_status("Ended"), "ended");
        assert_eq!(normalize_sonarr_status("Canceled"), "ended");
        assert_eq!(normalize_sonarr_status("Planned"), "upcoming");
        assert_eq!(normalize_sonarr_status("Deleted"), "deleted");
    }

    #[test]
    fn audio_and_subtitle_languages_format_for_bazarr() {
        let langs = arr_languages_from_audio(Some("eng, jpn"));
        assert_eq!(
            langs,
            vec![
                json!({ "id": 1, "name": "English" }),
                json!({ "id": 8, "name": "Japanese" }),
            ]
        );
        assert_eq!(
            arr_languages_from_audio(None),
            vec![json!({ "id": 1, "name": "English" })]
        );
        assert_eq!(format_media_info_languages(Some("eng, jpn")), "eng/jpn");
        assert_eq!(format_media_info_languages(Some("eng/spa, fre")), "eng/spa/fre");
        assert_eq!(format_media_info_languages(None), "");
    }

    #[test]
    fn title_slug_generation_is_clean() {
        assert_eq!(make_title_slug("Dune: Part Two"), "dune-part-two");
        assert_eq!(make_title_slug("  Severance!  "), "severance");
    }
}
