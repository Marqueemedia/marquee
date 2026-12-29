//! Arr v3 JSON resource mappers for movies, series, movie files, and episode files.
//!
//! Owns `movie_to_arr_json`, `series_to_arr_json`, `movie_file_to_arr_json`, and
//! `episode_file_to_arr_json`. Does *not* own database loading (`scope_queries.rs`) or route handlers.
//! Invariant: emits consistent Radarr/Sonarr v3 `mediaInfo`, `images[]`, and `statistics` shapes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use chrono::Utc;
use serde_json::{Value, json};

use marquee_core::{MediaFileView, MediaItemDetail, VersionTargetDetail};
use marquee_domain::parser::strip_known_extension;
use marquee_domain::quality::CompiledRuleset;
use marquee_domain::{ExternalIdProvider, MinimumAvailability, RatingSource};

use super::formatting::{
    arr_languages_from_audio, arr_original_language, arr_quality_payload,
    compute_movie_is_available, ext_id_int, ext_id_str, extract_media_info_json,
    format_arr_utc_datetime, format_media_info_languages, join_abs_path, make_clean_title,
    make_title_slug, normalize_radarr_status, normalize_sonarr_status, parse_audio_channels_f64,
    parse_iso_date,
};
use super::mediacover::{arr_season_images_json, arr_target_images_json};
use crate::ArrScope;
use crate::quality::{arr_custom_formats_for_file, indexer_flag_name_to_id};

#[derive(Debug, Clone)]
pub(crate) struct MediaCoverCtx {
    pub scope: ArrScope,
    pub base_path: String,
    pub cache_enabled: bool,
    pub season_posters_enabled: bool,
    pub ruleset: Option<Arc<CompiledRuleset>>,
}

fn file_indexer_flags_mask(flags: &[String]) -> i64 {
    flags
        .iter()
        .filter_map(|f| indexer_flag_name_to_id(f))
        .fold(0, |acc, bit| acc | bit)
}

fn build_alternate_titles_json(item: &MediaItemDetail) -> Vec<Value> {
    item.aliases
        .iter()
        .map(|a| {
            json!({
                "sourceType": "tmdb",
                "title": a.alias,
                "cleanTitle": make_clean_title(&a.alias),
            })
        })
        .collect()
}

fn build_media_info_json(file: &MediaFileView) -> Value {
    let extra = extract_media_info_json(file.media_info_json.as_deref());
    json!({
        "audioBitrate": extra.audio_bitrate,
        "audioChannels": parse_audio_channels_f64(file.audio_channels.as_deref()),
        "audioCodec": file.audio_codec.clone().unwrap_or_default(),
        "audioLanguages": format_media_info_languages(file.audio_languages.as_deref()),
        "audioStreamCount": extra.audio_stream_count,
        "videoBitDepth": extra.video_bit_depth,
        "videoBitrate": extra.video_bitrate,
        "videoCodec": file.video_codec.clone().unwrap_or_default(),
        "videoFps": extra.video_fps,
        "videoDynamicRange": file.hdr_format.clone().unwrap_or_default(),
        "videoDynamicRangeType": file.hdr_format.clone().unwrap_or_default(),
        "resolution": file.resolution.clone().unwrap_or_default(),
        "runTime": extra.run_time,
        "scanType": extra.scan_type,
        "subtitles": format_media_info_languages(file.subtitle_languages.as_deref()),
    })
}

pub(crate) fn movie_file_to_arr_json(
    file: &MediaFileView,
    target_id: i64,
    folder_abs: &str,
    cutoff_met: bool,
    original_language: Option<&str>,
    ruleset: Option<&CompiledRuleset>,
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
        "customFormats": arr_custom_formats_for_file(file, original_language, ruleset),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "indexerFlags": file_indexer_flags_mask(&file.indexer_flags),
        "qualityCutoffNotMet": !cutoff_met,
        "languages": arr_languages_from_audio(file.audio_languages.as_deref()),
        "mediaInfo": build_media_info_json(file),
    })
}

pub(crate) fn episode_file_to_arr_json(
    file: &MediaFileView,
    target_id: i64,
    season_number: i32,
    folder_abs: &str,
    cutoff_met: bool,
    original_language: Option<&str>,
    ruleset: Option<&CompiledRuleset>,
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
        "customFormats": arr_custom_formats_for_file(file, original_language, ruleset),
        "customFormatScore": file.custom_format_score.unwrap_or(0),
        "indexerFlags": file_indexer_flags_mask(&file.indexer_flags),
        "qualityCutoffNotMet": !cutoff_met,
        "languages": arr_languages_from_audio(file.audio_languages.as_deref()),
        "mediaInfo": build_media_info_json(file),
    })
}

pub(crate) fn movie_to_arr_json(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    let s = &target.summary;
    let root_path = rf_map
        .get(&s.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root_path, &s.folder_path);
    let primary_file = target.files.first().map(|f| {
        movie_file_to_arr_json(
            f,
            s.id.as_i64(),
            &folder_abs,
            s.cutoff_met,
            item.original_language.as_deref(),
            cover_ctx.ruleset.as_deref(),
        )
    });
    let min_avail = match s.minimum_availability {
        MinimumAvailability::Announced => "announced",
        MinimumAvailability::InCinemas => "inCinemas",
        MinimumAvailability::Released => "released",
    };
    let last_write = item.artwork_updated_at.unwrap_or(item.updated_at);
    let images = arr_target_images_json(
        cover_ctx.scope,
        &cover_ctx.base_path,
        cover_ctx.cache_enabled,
        s.id.as_i64(),
        item.poster_url.as_deref(),
        item.backdrop_url.as_deref(),
        item.banner_url.as_deref(),
        item.clearlogo_url.as_deref(),
        last_write,
    );
    let norm_status = normalize_radarr_status(&item.status);
    let is_available = compute_movie_is_available(target, item, norm_status);
    let release_groups: Vec<String> = target
        .files
        .iter()
        .filter_map(|f| f.release_group.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut ratings = json!({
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
    });
    if let Some(rmap) = ratings.as_object_mut() {
        for r in &item.ratings {
            match r.source {
                RatingSource::RtCritics => {
                    rmap.insert(
                        "rottenTomatoes".to_string(),
                        json!({
                            "votes": r.votes.unwrap_or(0),
                            "value": r.normalized_score,
                            "type": "critic",
                        }),
                    );
                }
                RatingSource::Metacritic => {
                    rmap.insert(
                        "metacritic".to_string(),
                        json!({
                            "votes": r.votes.unwrap_or(0),
                            "value": r.normalized_score,
                            "type": "user",
                        }),
                    );
                }
                RatingSource::Trakt => {
                    rmap.insert(
                        "trakt".to_string(),
                        json!({
                            "votes": r.votes.unwrap_or(0),
                            "value": r.score,
                            "type": "user",
                        }),
                    );
                }
                _ => {}
            }
        }
    }

    let mut obj = json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "originalTitle": item.original_title.as_deref().unwrap_or(&item.title),
        "originalLanguage": arr_original_language(item.original_language.as_deref()),
        "alternateTitles": build_alternate_titles_json(item),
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
        "studio": item.movie_details.as_ref().and_then(|d| d.studio.as_deref()).unwrap_or(""),
        "youTubeTrailerId": item.movie_details.as_ref().and_then(|d| d.youtube_trailer_id.as_deref()).unwrap_or(""),
        "popularity": item.movie_details.as_ref().and_then(|d| d.popularity).unwrap_or(0.0),
        "ratings": ratings,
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
        if item.collection_id.is_some()
            && let Some(cname) = item.collection_name.as_deref().filter(|n| !n.trim().is_empty())
        {
            map.insert(
                "collection".to_string(),
                json!({
                    "title": cname,
                    "name": cname,
                }),
            );
        }
        let in_cinemas = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.in_cinemas_date.as_deref()),
        );
        let digital_rel = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.digital_release_date.as_deref()),
        );
        let physical_rel = format_arr_utc_datetime(
            item.movie_details
                .as_ref()
                .and_then(|d| d.physical_release_date.as_deref()),
        );
        if let Some(dt) = in_cinemas.clone() {
            map.insert("inCinemas".to_string(), json!(dt));
        }
        if let Some(dt) = digital_rel.clone() {
            map.insert("digitalRelease".to_string(), json!(dt));
        }
        if let Some(dt) = physical_rel.clone() {
            map.insert("physicalRelease".to_string(), json!(dt));
        }
        if let Some(rel) = digital_rel.or(physical_rel).or(in_cinemas) {
            map.insert("releaseDate".to_string(), json!(rel));
        }
    }
    obj
}

pub(crate) fn series_to_arr_json(
    target: &VersionTargetDetail,
    item: &MediaItemDetail,
    rf_map: &HashMap<i64, String>,
    cover_ctx: &MediaCoverCtx,
) -> Value {
    let s = &target.summary;
    let root_path = rf_map
        .get(&s.root_folder_id.as_i64())
        .cloned()
        .unwrap_or_default();
    let folder_abs = join_abs_path(&root_path, &s.folder_path);

    let now_utc = Utc::now();
    let mut ep_air_map: HashMap<i64, Option<chrono::DateTime<Utc>>> = HashMap::new();
    let mut first_aired: Option<chrono::DateTime<Utc>> = None;
    let mut last_aired: Option<chrono::DateTime<Utc>> = None;
    let mut prev_airing: Option<chrono::DateTime<Utc>> = None;
    let mut next_airing: Option<chrono::DateTime<Utc>> = None;
    for season in &item.seasons {
        for ep in &season.episodes {
            let dt = ep.air_timestamp.or_else(|| {
                parse_iso_date(ep.air_date.as_deref())
                    .and_then(|d| d.and_hms_opt(0, 0, 0))
                    .map(|ndt| chrono::DateTime::<Utc>::from_naive_utc_and_offset(ndt, Utc))
            });
            ep_air_map.insert(ep.id.as_i64(), dt);
            if season.season_number > 0
                && let Some(dt) = dt
            {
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

    #[derive(Default)]
    struct SeasonAcc {
        total: i32,
        episode_count: i32,
        files: i32,
        any_mon: bool,
        size_bytes: i64,
        prev_airing: Option<chrono::DateTime<Utc>>,
        next_airing: Option<chrono::DateTime<Utc>>,
        release_groups: BTreeSet<String>,
    }

    // Aggregate per-season stats using Sonarr v4 unaired-episode exclusion:
    // `episodeCount` only counts episodes that already have a file OR are monitored and aired.
    let mut ep_to_season: HashMap<i64, i32> = HashMap::with_capacity(target.episodes.len());
    let mut season_stats: BTreeMap<i32, SeasonAcc> = BTreeMap::new();
    let mut series_episode_count: i32 = 0;
    let mut series_file_count: i32 = 0;
    let mut series_release_groups: BTreeSet<String> = BTreeSet::new();
    for ep in &target.episodes {
        ep_to_season.insert(ep.episode_id.as_i64(), ep.season_number);
        let entry = season_stats.entry(ep.season_number).or_default();
        entry.total += 1;
        if ep.monitored {
            entry.any_mon = true;
        }
        let air_dt = ep_air_map.get(&ep.episode_id.as_i64()).copied().flatten();
        if let Some(dt) = air_dt {
            if dt <= now_utc {
                entry.prev_airing = Some(entry.prev_airing.map_or(dt, |cur| cur.max(dt)));
            } else {
                entry.next_airing = Some(entry.next_airing.map_or(dt, |cur| cur.min(dt)));
            }
        }
        let is_aired = air_dt.is_some_and(|dt| dt <= now_utc);
        if ep.has_file {
            entry.files += 1;
        }
        let counts_in_ep_count = ep.has_file || (ep.monitored && is_aired);
        if counts_in_ep_count {
            entry.episode_count += 1;
        }
        if ep.season_number > 0 {
            if ep.has_file {
                series_file_count += 1;
            }
            if counts_in_ep_count {
                series_episode_count += 1;
            }
        }
    }
    for f in &target.files {
        let rg = f
            .release_group
            .as_deref()
            .map(str::trim)
            .filter(|g| !g.is_empty());
        if let Some(g) = rg {
            series_release_groups.insert(g.to_string());
        }
        if let Some(sn) = f
            .episode_ids
            .first()
            .and_then(|eid| ep_to_season.get(&eid.as_i64()).copied())
            && let Some(entry) = season_stats.get_mut(&sn)
        {
            entry.size_bytes = entry.size_bytes.saturating_add(f.size_bytes);
            if let Some(g) = rg {
                entry.release_groups.insert(g.to_string());
            }
        }
    }

    let last_write = item.artwork_updated_at.unwrap_or(item.updated_at);
    let season_poster_map: HashMap<i32, &str> = item
        .seasons
        .iter()
        .filter_map(|ss| {
            ss.poster_url
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| (ss.season_number, p))
        })
        .collect();
    let regular_season_count = season_stats.keys().filter(|&&sn| sn > 0).count();
    let seasons: Vec<Value> = season_stats
        .into_iter()
        .map(|(sn, acc)| {
            let pct = if acc.episode_count > 0 {
                (f64::from(acc.files) / f64::from(acc.episode_count)) * 100.0
            } else {
                0.0
            };
            let mut stats = json!({
                "episodeFileCount": acc.files,
                "episodeCount": acc.episode_count,
                "totalEpisodeCount": acc.total,
                "sizeOnDisk": acc.size_bytes,
                "releaseGroups": acc.release_groups.into_iter().collect::<Vec<_>>(),
                "percentOfEpisodes": pct,
            });
            if let Some(sm) = stats.as_object_mut() {
                if let Some(dt) = acc.prev_airing {
                    sm.insert("previousAiring".to_string(), json!(dt));
                }
                if let Some(dt) = acc.next_airing {
                    sm.insert("nextAiring".to_string(), json!(dt));
                }
            }
            let mut season_obj = json!({
                "seasonNumber": sn,
                "monitored": acc.any_mon,
                "statistics": stats,
            });
            if let Some(poster) = season_poster_map.get(&sn).copied()
                && let Some(imgs) = arr_season_images_json(
                    cover_ctx.scope,
                    &cover_ctx.base_path,
                    cover_ctx.cache_enabled && cover_ctx.season_posters_enabled,
                    s.id.as_i64(),
                    sn,
                    Some(poster),
                    last_write,
                )
                && let Some(obj) = season_obj.as_object_mut()
            {
                obj.insert("images".to_string(), Value::Array(imgs));
            }
            season_obj
        })
        .collect();

    let series_type = item
        .series_details
        .as_ref()
        .map(|d| d.series_type.as_str())
        .unwrap_or("standard");
    let images = arr_target_images_json(
        cover_ctx.scope,
        &cover_ctx.base_path,
        cover_ctx.cache_enabled,
        s.id.as_i64(),
        item.poster_url.as_deref(),
        item.backdrop_url.as_deref(),
        item.banner_url.as_deref(),
        item.clearlogo_url.as_deref(),
        last_write,
    );
    let total_eps = target
        .episodes
        .iter()
        .filter(|e| e.season_number > 0)
        .count() as i32;
    let pct = if series_episode_count > 0 {
        (f64::from(series_file_count) / f64::from(series_episode_count)) * 100.0
    } else {
        0.0
    };
    let norm_status = normalize_sonarr_status(&item.status);

    let ratings = json!({
        "votes": item.imdb_votes.or(item.tmdb_votes).unwrap_or(0),
        "value": item.imdb_rating.or(item.tmdb_rating).unwrap_or(0.0),
    });
    let statistics = json!({
        "seasonCount": regular_season_count,
        "episodeFileCount": series_file_count,
        "episodeCount": series_episode_count,
        "totalEpisodeCount": total_eps,
        "sizeOnDisk": s.total_size_bytes,
        "releaseGroups": series_release_groups.into_iter().collect::<Vec<_>>(),
        "percentOfEpisodes": pct,
    });
    let mut obj = json!({
        "id": s.id.as_i64(),
        "title": item.title,
        "alternateTitles": build_alternate_titles_json(item),
        "sortTitle": item.sort_title,
        "cleanTitle": make_clean_title(&item.title),
        "titleSlug": make_title_slug(&item.title),
        "status": norm_status,
        "ended": norm_status == "ended",
        "overview": item.overview.clone().unwrap_or_default(),
        "network": item.series_details.as_ref().and_then(|d| d.network_name.clone()).unwrap_or_default(),
        "airTime": item.series_details.as_ref().and_then(|d| d.air_time.as_deref()).unwrap_or(""),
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
        "useSceneNumbering": item.seasons.iter().flat_map(|ss| &ss.episodes).any(|e| {
            e.scene_season_number.is_some()
                || e.scene_episode_number.is_some()
                || e.scene_absolute_number.is_some()
        }),
        "runtime": item.runtime_mins.unwrap_or(0),
        "tvdbId": ext_id_int(item, ExternalIdProvider::Tvdb).unwrap_or(0),
        "tmdbId": ext_id_int(item, ExternalIdProvider::TmdbTv).unwrap_or(0),
        "tvMazeId": ext_id_int(item, ExternalIdProvider::Tvmaze).unwrap_or(0),
        "imdbId": ext_id_str(item, ExternalIdProvider::Imdb).unwrap_or_default(),
        "certification": item.content_rating.clone().unwrap_or_default(),
        "ratings": ratings,
        "seriesType": series_type,
        "genres": item.genres.iter().map(|g| g.name.clone()).collect::<Vec<_>>(),
        "tags": s.tag_ids.iter().map(|t| t.as_i64()).collect::<Vec<_>>(),
        "added": s.created_at,
        "statistics": statistics,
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
