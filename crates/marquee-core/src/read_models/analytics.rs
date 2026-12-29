//! Strictly read-only (`ReadDb`) library codec, HDR, resolution, audio, bitrate, and health analytics.
//!
//! Owns `ReadModelService::get_library_analytics` and its DTOs (`LibraryAnalyticsView`,
//! `AnalyticsBucket`, `LibraryStorageSummary`, `AnalyticsOutlierRow`).
//! Does *not* perform writes, disk probing, or introduce new tables — aggregates over existing
//! `libraries`, `version_targets`, `media_files`, and `media_items` rows in memory for dual
//! SQLite + PostgreSQL parity without dialect-specific JSON SQL.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use marquee_db::entities::{libraries, media_files, version_targets};
use marquee_domain::{LibraryId, MediaFileId, MediaItemId, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReadModelService, fetch_media_items_by_ids};
use crate::error::CoreError;

const DEFAULT_OUTLIER_LIMIT: usize = 20;
const MAX_OUTLIER_LIMIT: usize = 50;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnalyticsBucket {
    pub label: String,
    pub file_count: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LibraryStorageSummary {
    pub library_id: LibraryId,
    pub library_name: String,
    pub media_type: String,
    pub file_count: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalyticsOutlierRow {
    pub media_file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub library_name: String,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub relative_path: String,
    pub size_bytes: u64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub hdr_format: Option<String>,
    pub audio_codec: Option<String>,
    pub duration_secs: Option<u64>,
    pub mb_per_minute: Option<f64>,
    pub is_legacy_codec: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LibraryAnalyticsView {
    pub library_id: Option<LibraryId>,
    pub total_files: u64,
    pub total_size_bytes: u64,
    pub total_targets_with_files: u64,
    pub legacy_codec_files: u64,
    pub legacy_codec_bytes: u64,
    pub missing_subtitle_files: u64,
    pub missing_audio_lang_files: u64,
    pub unprobed_files: u64,
    pub video_codecs: Vec<AnalyticsBucket>,
    pub hdr_formats: Vec<AnalyticsBucket>,
    pub resolutions: Vec<AnalyticsBucket>,
    pub audio_codecs: Vec<AnalyticsBucket>,
    pub libraries: Vec<LibraryStorageSummary>,
    pub largest_files: Vec<AnalyticsOutlierRow>,
    pub highest_bitrate_files: Vec<AnalyticsOutlierRow>,
    pub unprobed_sample: Vec<AnalyticsOutlierRow>,
}

fn normalize_video_codec(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Unknown";
    };
    let lower = s.to_ascii_lowercase();
    if lower.contains("av1") || lower.contains("av01") {
        "AV1"
    } else if lower.contains("hevc")
        || lower.contains("h.265")
        || lower.contains("h265")
        || lower.contains("x265")
    {
        "HEVC / H.265"
    } else if lower.contains("avc")
        || lower.contains("h.264")
        || lower.contains("h264")
        || lower.contains("x264")
    {
        "H.264 / AVC"
    } else if lower.contains("vc-1") || lower.contains("vc1") || lower.contains("wvc1") {
        "VC-1"
    } else if lower.contains("mpeg2") || lower.contains("mpeg-2") || lower.contains("mp2v") {
        "MPEG-2"
    } else {
        "Other"
    }
}

fn is_legacy_video_codec(norm: &str) -> bool {
    !matches!(norm, "AV1" | "HEVC / H.265" | "Unknown")
}

fn normalize_hdr_format(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "SDR";
    };
    let lower = s.to_ascii_lowercase();
    if lower.contains("dolby") || lower.contains("dovi") || lower == "dv" {
        "Dolby Vision"
    } else if lower.contains("hdr10+") || lower.contains("hdr10plus") {
        "HDR10+"
    } else if lower.contains("hdr10") || lower == "hdr" {
        "HDR10"
    } else if lower.contains("hlg") {
        "HLG"
    } else if lower.contains("sdr") {
        "SDR"
    } else {
        "HDR10"
    }
}

fn normalize_resolution(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Unknown";
    };
    let lower = s.to_ascii_lowercase();
    if lower.contains("2160") || lower.contains("4k") || lower.contains("uhd") {
        "2160p"
    } else if lower.contains("1080") {
        "1080p"
    } else if lower.contains("720") {
        "720p"
    } else if lower.contains("480") || lower.contains("576") || lower.contains("sd") {
        "SD"
    } else {
        "Unknown"
    }
}

fn normalize_audio_codec(raw: Option<&str>) -> &'static str {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Unknown";
    };
    let lower = s.to_ascii_lowercase();
    if lower.contains("truehd") && lower.contains("atmos") {
        "TrueHD Atmos"
    } else if lower.contains("truehd") {
        "TrueHD"
    } else if lower.contains("dts-hd ma") || lower.contains("dts-hd.ma") || lower.contains("dtshd") {
        "DTS-HD MA"
    } else if lower.contains("dts:x") || lower.contains("dts-x") || lower.contains("dtsx") {
        "DTS:X"
    } else if lower.contains("dts") {
        "DTS"
    } else if (lower.contains("eac3") || lower.contains("e-ac-3") || lower.contains("dd+") || lower.contains("ddp"))
        && lower.contains("atmos")
    {
        "EAC3 Atmos"
    } else if lower.contains("eac3")
        || lower.contains("e-ac-3")
        || lower.contains("dd+")
        || lower.contains("ddp")
    {
        "EAC3"
    } else if lower.contains("ac3") || lower.contains("ac-3") || lower.contains("dd5") || lower == "dd" {
        "AC3"
    } else if lower.contains("flac") {
        "FLAC"
    } else if lower.contains("opus") {
        "Opus"
    } else if lower.contains("aac") {
        "AAC"
    } else {
        "Other"
    }
}

fn extract_duration_secs_from_media_info(raw: Option<&str>) -> Option<u64> {
    let text = raw.map(str::trim).filter(|s| !s.is_empty())?;
    let val: Value = serde_json::from_str(text).ok()?;
    let parse_num = |v: &Value| -> Option<u64> {
        v.as_u64()
            .or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f.round() as u64)
            })
            .or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f.round() as u64)
            })
    };
    for key in ["duration_secs", "duration_seconds", "duration"] {
        if let Some(secs) = val.get(key).and_then(parse_num).filter(|&s| s >= 60) {
            return Some(secs);
        }
    }
    None
}

fn compute_mb_per_minute(size_bytes: u64, duration_secs: Option<u64>) -> Option<f64> {
    let secs = duration_secs.filter(|&s| s >= 60)?;
    let mb = size_bytes as f64 / 1_048_576.0;
    let mins = secs as f64 / 60.0;
    let rate = mb / mins;
    rate.is_finite().then(|| (rate * 10.0).round() / 10.0)
}

fn has_non_empty_language_field(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|s| !s.is_empty() && s != "[]" && !s.eq_ignore_ascii_case("und"))
}

fn add_bucket(map: &mut HashMap<&'static str, (u64, u64)>, label: &'static str, size_bytes: u64) {
    let entry = map.entry(label).or_insert((0, 0));
    entry.0 = entry.0.saturating_add(1);
    entry.1 = entry.1.saturating_add(size_bytes);
}

fn finalize_buckets(map: HashMap<&'static str, (u64, u64)>) -> Vec<AnalyticsBucket> {
    let mut out: Vec<AnalyticsBucket> = map
        .into_iter()
        .map(|(label, (file_count, size_bytes))| AnalyticsBucket {
            label: label.to_string(),
            file_count,
            size_bytes,
        })
        .collect();
    out.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| b.file_count.cmp(&a.file_count))
            .then_with(|| a.label.cmp(&b.label))
    });
    out
}

impl ReadModelService {
    /// Computes read-only library codec, HDR, resolution, audio, storage, and health analytics
    /// across existing `media_files` metadata (optionally scoped to a single `library_id`).
    pub async fn get_library_analytics(
        &self,
        library_id: Option<LibraryId>,
        outlier_limit: usize,
    ) -> Result<LibraryAnalyticsView, CoreError> {
        let limit = if outlier_limit == 0 {
            DEFAULT_OUTLIER_LIMIT
        } else {
            outlier_limit.min(MAX_OUTLIER_LIMIT)
        };
        let conn = self.db.read().conn();

        let all_libs = libraries::Entity::find()
            .order_by_asc(libraries::Column::Name)
            .all(conn)
            .await?;
        let libs_by_id: HashMap<i64, libraries::Model> =
            all_libs.iter().map(|l| (l.id, l.clone())).collect();

        let mut target_query = version_targets::Entity::find();
        if let Some(lid) = library_id {
            target_query = target_query.filter(version_targets::Column::LibraryId.eq(lid.as_i64()));
        }
        let targets = target_query.all(conn).await?;
        let targets_by_id: HashMap<i64, version_targets::Model> =
            targets.into_iter().map(|t| (t.id, t)).collect();

        let mut files: Vec<media_files::Model> = Vec::new();
        if library_id.is_some() {
            let target_ids: Vec<i64> = targets_by_id.keys().copied().collect();
            for chunk in target_ids.chunks(super::IN_CHUNK_SIZE) {
                let mut rows = media_files::Entity::find()
                    .filter(media_files::Column::VersionTargetId.is_in(chunk.to_vec()))
                    .all(conn)
                    .await?;
                files.append(&mut rows);
            }
        } else {
            files = media_files::Entity::find().all(conn).await?;
        }

        let mut total_files = 0u64;
        let mut total_size_bytes = 0u64;
        let mut targets_with_files: HashSet<i64> = HashSet::new();
        let mut legacy_codec_files = 0u64;
        let mut legacy_codec_bytes = 0u64;
        let mut missing_subtitle_files = 0u64;
        let mut missing_audio_lang_files = 0u64;
        let mut unprobed_files = 0u64;

        let mut video_map: HashMap<&'static str, (u64, u64)> = HashMap::new();
        let mut hdr_map: HashMap<&'static str, (u64, u64)> = HashMap::new();
        let mut res_map: HashMap<&'static str, (u64, u64)> = HashMap::new();
        let mut audio_map: HashMap<&'static str, (u64, u64)> = HashMap::new();
        let mut lib_storage: HashMap<i64, (u64, u64)> = HashMap::new();

        struct CandidateFile<'a> {
            file: &'a media_files::Model,
            target: &'a version_targets::Model,
            size_bytes: u64,
            duration_secs: Option<u64>,
            norm_video: &'static str,
            norm_hdr: &'static str,
            norm_res: &'static str,
            norm_audio: &'static str,
            is_legacy: bool,
            is_unprobed: bool,
        }

        let mut candidates: Vec<CandidateFile<'_>> = Vec::with_capacity(files.len());
        let mut needed_media_item_ids: HashSet<i64> = HashSet::new();

        for f in &files {
            let Some(target) = targets_by_id.get(&f.version_target_id) else {
                continue;
            };
            let size_bytes = f.size_bytes.max(0) as u64;
            total_files = total_files.saturating_add(1);
            total_size_bytes = total_size_bytes.saturating_add(size_bytes);
            targets_with_files.insert(target.id);

            let norm_video = normalize_video_codec(f.video_codec.as_deref());
            let norm_hdr = normalize_hdr_format(f.hdr_format.as_deref());
            let norm_res = normalize_resolution(f.resolution.as_deref());
            let norm_audio = normalize_audio_codec(f.audio_codec.as_deref());
            let is_legacy = is_legacy_video_codec(norm_video);
            let is_unprobed = f.video_codec.is_none() && f.media_info_json.is_none();

            if is_legacy {
                legacy_codec_files = legacy_codec_files.saturating_add(1);
                legacy_codec_bytes = legacy_codec_bytes.saturating_add(size_bytes);
            }
            if !has_non_empty_language_field(f.subtitle_languages.as_deref()) {
                missing_subtitle_files = missing_subtitle_files.saturating_add(1);
            }
            if !has_non_empty_language_field(f.audio_languages.as_deref()) {
                missing_audio_lang_files = missing_audio_lang_files.saturating_add(1);
            }
            if is_unprobed {
                unprobed_files = unprobed_files.saturating_add(1);
            }

            add_bucket(&mut video_map, norm_video, size_bytes);
            add_bucket(&mut hdr_map, norm_hdr, size_bytes);
            add_bucket(&mut res_map, norm_res, size_bytes);
            add_bucket(&mut audio_map, norm_audio, size_bytes);

            let lib_entry = lib_storage.entry(target.library_id).or_insert((0, 0));
            lib_entry.0 = lib_entry.0.saturating_add(1);
            lib_entry.1 = lib_entry.1.saturating_add(size_bytes);

            let duration_secs = extract_duration_secs_from_media_info(f.media_info_json.as_deref());
            needed_media_item_ids.insert(target.media_item_id);
            candidates.push(CandidateFile {
                file: f,
                target,
                size_bytes,
                duration_secs,
                norm_video,
                norm_hdr,
                norm_res,
                norm_audio,
                is_legacy,
                is_unprobed,
            });
        }

        let item_ids_vec: Vec<i64> = needed_media_item_ids.into_iter().collect();
        let items_by_id = fetch_media_items_by_ids(conn, &item_ids_vec).await?;

        let build_row = |c: &CandidateFile<'_>| -> AnalyticsOutlierRow {
            let item = items_by_id.get(&c.target.media_item_id);
            let lib = libs_by_id.get(&c.target.library_id);
            let duration_secs = c.duration_secs.or_else(|| {
                item.filter(|m| m.media_type == "movie")
                    .and_then(|m| m.runtime_mins)
                    .filter(|&mins| mins > 0)
                    .map(|mins| (mins as u64) * 60)
            });
            let mb_per_minute = compute_mb_per_minute(c.size_bytes, duration_secs);
            AnalyticsOutlierRow {
                media_file_id: MediaFileId::new(c.file.id),
                media_item_id: MediaItemId::new(c.target.media_item_id),
                version_target_id: VersionTargetId::new(c.target.id),
                library_id: LibraryId::new(c.target.library_id),
                library_name: lib
                    .map(|l| l.name.clone())
                    .unwrap_or_else(|| format!("Library #{}", c.target.library_id)),
                media_type: item
                    .map(|m| m.media_type.clone())
                    .unwrap_or_else(|| "movie".to_string()),
                title: item
                    .map(|m| m.title.clone())
                    .unwrap_or_else(|| format!("Media #{}", c.target.media_item_id)),
                year: item.and_then(|m| m.year),
                relative_path: c.file.relative_path.clone(),
                size_bytes: c.size_bytes,
                resolution: Some(c.norm_res.to_string()).filter(|s| s != "Unknown"),
                video_codec: Some(c.norm_video.to_string()).filter(|s| s != "Unknown"),
                hdr_format: Some(c.norm_hdr.to_string()),
                audio_codec: Some(c.norm_audio.to_string()).filter(|s| s != "Unknown"),
                duration_secs,
                mb_per_minute,
                is_legacy_codec: c.is_legacy,
            }
        };

        let mut largest_refs: Vec<&CandidateFile<'_>> = candidates.iter().collect();
        largest_refs.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| a.file.id.cmp(&b.file.id))
        });
        let largest_files: Vec<AnalyticsOutlierRow> =
            largest_refs.into_iter().take(limit).map(build_row).collect();

        let mut bitrate_rows: Vec<AnalyticsOutlierRow> = candidates
            .iter()
            .map(build_row)
            .filter(|r| r.mb_per_minute.is_some())
            .collect();
        bitrate_rows.sort_by(|a, b| {
            b.mb_per_minute
                .unwrap_or(0.0)
                .partial_cmp(&a.mb_per_minute.unwrap_or(0.0))
                .unwrap_or(Ordering::Equal)
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
        });
        bitrate_rows.truncate(limit);

        let mut unprobed_refs: Vec<&CandidateFile<'_>> =
            candidates.iter().filter(|c| c.is_unprobed).collect();
        unprobed_refs.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
        let unprobed_sample: Vec<AnalyticsOutlierRow> = unprobed_refs
            .into_iter()
            .take(limit)
            .map(build_row)
            .collect();

        let mut library_summaries: Vec<LibraryStorageSummary> = all_libs
            .into_iter()
            .filter(|l| library_id.is_none() || Some(LibraryId::new(l.id)) == library_id)
            .map(|l| {
                let (file_count, size_bytes) = lib_storage.get(&l.id).copied().unwrap_or((0, 0));
                LibraryStorageSummary {
                    library_id: LibraryId::new(l.id),
                    library_name: l.name,
                    media_type: l.media_type,
                    file_count,
                    size_bytes,
                }
            })
            .collect();
        library_summaries.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| a.library_name.cmp(&b.library_name))
        });

        Ok(LibraryAnalyticsView {
            library_id,
            total_files,
            total_size_bytes,
            total_targets_with_files: targets_with_files.len() as u64,
            legacy_codec_files,
            legacy_codec_bytes,
            missing_subtitle_files,
            missing_audio_lang_files,
            unprobed_files,
            video_codecs: finalize_buckets(video_map),
            hdr_formats: finalize_buckets(hdr_map),
            resolutions: finalize_buckets(res_map),
            audio_codecs: finalize_buckets(audio_map),
            libraries: library_summaries,
            largest_files,
            highest_bitrate_files: bitrate_rows,
            unprobed_sample,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use marquee_db::entities::{libraries, media_files, media_items, root_folders, version_targets};
    use sea_orm::{ActiveModelTrait, Set};
    use tempfile::TempDir;

    use super::*;
    use crate::settings::SettingsService;

    #[test]
    fn normalizers_classify_codecs_hdr_resolution_and_audio() {
        assert_eq!(normalize_video_codec(Some("h265")), "HEVC / H.265");
        assert_eq!(normalize_video_codec(Some("av01")), "AV1");
        assert_eq!(normalize_video_codec(Some("x264")), "H.264 / AVC");
        assert!(is_legacy_video_codec("H.264 / AVC"));
        assert!(!is_legacy_video_codec("HEVC / H.265"));
        assert_eq!(normalize_hdr_format(Some("Dolby Vision Profile 8")), "Dolby Vision");
        assert_eq!(normalize_hdr_format(None), "SDR");
        assert_eq!(normalize_resolution(Some("2160p")), "2160p");
        assert_eq!(normalize_audio_codec(Some("TrueHD Atmos")), "TrueHD Atmos");
        assert_eq!(normalize_audio_codec(Some("DTS-HD MA 7.1")), "DTS-HD MA");
        assert_eq!(
            compute_mb_per_minute(120 * 1_048_576, Some(3600)),
            Some(2.0)
        );
    }

    #[tokio::test]
    async fn library_analytics_aggregates_buckets_outliers_and_library_filter() {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("analytics.db");
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        let pools = crate::connect_migrate_and_bootstrap(&url).await.unwrap();
        let key = std::sync::Arc::new(crate::crypto::SecretKey::ephemeral_for_tests());
        let cfg = crate::config_store::ConfigStore::new(pools.clone(), key);
        let settings = SettingsService::new(
            cfg,
            marquee_integrations::HttpClientFactory::new_default(),
        );
        let rm = ReadModelService::new(pools.clone(), settings);

        let now = Utc::now().fixed_offset();
        let (lib1_id, lib2_id) = pools
            .write_tx(|tx| {
                Box::pin(async move {
                    let lib1 = libraries::ActiveModel {
                        name: Set("Movies 4K".to_string()),
                        media_type: Set("movie".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let lib2 = libraries::ActiveModel {
                        name: Set("TV".to_string()),
                        media_type: Set("series".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let m1 = media_items::ActiveModel {
                        media_type: Set("movie".to_string()),
                        title: Set("Heavy Movie".to_string()),
                        sort_title: Set("heavy movie".to_string()),
                        year: Set(Some(2025)),
                        runtime_mins: Set(Some(100)),
                        status: Set("released".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let m2 = media_items::ActiveModel {
                        media_type: Set("series".to_string()),
                        title: Set("Old Show".to_string()),
                        sort_title: Set("old show".to_string()),
                        year: Set(Some(2012)),
                        status: Set("ended".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf1 = root_folders::ActiveModel {
                        library_id: Set(lib1.id),
                        path: Set("/tmp/analytics-movies".to_string()),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let rf2 = root_folders::ActiveModel {
                        library_id: Set(lib2.id),
                        path: Set("/tmp/analytics-tv".to_string()),
                        is_default: Set(true),
                        created_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let t1 = version_targets::ActiveModel {
                        media_item_id: Set(m1.id),
                        library_id: Set(lib1.id),
                        root_folder_id: Set(rf1.id),
                        label: Set("4K".to_string()),
                        folder_path: Set("Heavy Movie (2025)".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    let t2 = version_targets::ActiveModel {
                        media_item_id: Set(m2.id),
                        library_id: Set(lib2.id),
                        root_folder_id: Set(rf2.id),
                        label: Set("1080p".to_string()),
                        folder_path: Set("Old Show (2012)".to_string()),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    media_files::ActiveModel {
                        version_target_id: Set(t1.id),
                        relative_path: Set("Heavy.Movie.2025.mkv".to_string()),
                        size_bytes: Set(10_485_760_000), // ~10000 MiB / 100m = 100 MB/min
                        resolution: Set(Some("2160p".to_string())),
                        video_codec: Set(Some("HEVC".to_string())),
                        hdr_format: Set(Some("Dolby Vision".to_string())),
                        audio_codec: Set(Some("TrueHD Atmos".to_string())),
                        audio_languages: Set(Some("eng".to_string())),
                        subtitle_languages: Set(Some("eng".to_string())),
                        media_info_json: Set(Some("{\"duration_secs\":6000}".to_string())),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    media_files::ActiveModel {
                        version_target_id: Set(t2.id),
                        relative_path: Set("Old.Show.S01E01.mkv".to_string()),
                        size_bytes: Set(1_048_576_000),
                        resolution: Set(Some("1080p".to_string())),
                        video_codec: Set(Some("H.264".to_string())),
                        media_info_json: Set(Some("{\"duration_secs\":2400}".to_string())),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    media_files::ActiveModel {
                        version_target_id: Set(t2.id),
                        relative_path: Set("Old.Show.S01E02.avi".to_string()),
                        size_bytes: Set(500_000_000),
                        discovered_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await?;
                    Ok::<_, CoreError>((lib1.id, lib2.id))
                })
            })
            .await
            .unwrap();

        let all = rm.get_library_analytics(None, 10).await.unwrap();
        assert_eq!(all.total_files, 3);
        assert_eq!(all.total_targets_with_files, 2);
        assert_eq!(all.legacy_codec_files, 1);
        assert_eq!(all.unprobed_files, 1);
        assert_eq!(all.missing_subtitle_files, 2);
        assert_eq!(all.missing_audio_lang_files, 2);
        assert_eq!(all.largest_files[0].title, "Heavy Movie");
        assert_eq!(all.highest_bitrate_files[0].mb_per_minute, Some(100.0));
        assert_eq!(all.unprobed_sample.len(), 1);
        assert_eq!(all.unprobed_sample[0].relative_path, "Old.Show.S01E02.avi");

        let scoped = rm
            .get_library_analytics(Some(LibraryId::new(lib1_id)), 10)
            .await
            .unwrap();
        assert_eq!(scoped.total_files, 1);
        assert_eq!(scoped.legacy_codec_files, 0);
        assert_eq!(scoped.libraries.len(), 1);
        assert_eq!(scoped.libraries[0].library_id, LibraryId::new(lib1_id));

        let scoped_tv = rm
            .get_library_analytics(Some(LibraryId::new(lib2_id)), 10)
            .await
            .unwrap();
        assert_eq!(scoped_tv.total_files, 2);
        assert_eq!(scoped_tv.legacy_codec_files, 1);
    }
}
