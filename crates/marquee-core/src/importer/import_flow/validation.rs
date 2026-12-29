//! Source-file validation, hygiene enforcement, episode matching, and `ffprobe` verdict helpers.
//!
//! Owns `validate_source_file`, `ImportService::enforce_hygiene`, `resolve_matched_episodes`,
//! `collect_superseded_entries`, `resolve_transfer_mode`, and `evaluate_ffprobe_verdict`.
//! Does *not* own disk transfers (`importer::transfer`) or DB commits (`import_flow::commit`).
//! Invariants: executes all blocking filesystem/canonicalization checks inside `spawn_blocking`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};

use marquee_db::entities::episodes;
use marquee_domain::EpisodeId;
use marquee_domain::hygiene::{CompiledHygienePolicy, HygieneVerdict};
use marquee_integrations::mediainfo::{ProbeError, ProbedMediaInfo};

use super::super::{ImportFileRequest, ImportMode, ImportService, TargetImportContext};
use crate::error::CoreError;
use crate::media_fs::{
    TransferMode, is_forbidden_system_path, is_within_data_dir,
    reject_ancestor_symlinks_for_field,
};

impl ImportService {
    pub(super) async fn enforce_hygiene(
        &self,
        ctx: &TargetImportContext,
        req: &ImportFileRequest,
        compiled_hygiene: &CompiledHygienePolicy,
    ) -> Result<String, CoreError> {
        let src_str = req.source_path.to_string_lossy().to_string();
        let src_file_name = req
            .source_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| src_str.clone());

        match compiled_hygiene.inspect(&[src_str.as_str()]) {
            HygieneVerdict::Clean => {
                if !marquee_domain::parser::is_video_file(&req.source_path) {
                    self.record_import_failed(
                        ctx,
                        req,
                        req.source_title.as_deref().unwrap_or(&src_file_name),
                        "not_a_video_file",
                        &src_str,
                    )
                    .await;
                    return Err(CoreError::validation(
                        format!(
                            "Source file '{}' is not a supported video file",
                            req.source_path.display()
                        ),
                        Some("source_path"),
                    ));
                }
                Ok(src_file_name)
            }
            HygieneVerdict::Blocked {
                reason,
                offending_file,
            } => {
                self.record_import_failed(
                    ctx,
                    req,
                    req.source_title.as_deref().unwrap_or(&src_file_name),
                    &reason,
                    &offending_file,
                )
                .await;
                Err(CoreError::validation(
                    format!("Import blocked by hygiene policy: {reason} ({offending_file})"),
                    Some("source_path"),
                ))
            }
            HygieneVerdict::PackedArchiveOnly => {
                self.record_import_failed(
                    ctx,
                    req,
                    req.source_title.as_deref().unwrap_or(&src_file_name),
                    "packed_archive_only",
                    &src_str,
                )
                .await;
                Err(CoreError::validation(
                    format!(
                        "Import blocked by hygiene policy: packed archive requires extraction ({src_str})"
                    ),
                    Some("source_path"),
                ))
            }
        }
    }
}

pub(super) async fn validate_source_file(
    source_path: &Path,
    data_dir: Option<&Path>,
) -> Result<i64, CoreError> {
    let raw = source_path.to_string_lossy();
    if raw.trim().is_empty() || raw.chars().any(char::is_control) {
        return Err(CoreError::validation(
            "source_path must be a non-empty path without control characters",
            Some("source_path"),
        ));
    }
    if !source_path.is_absolute() {
        return Err(CoreError::validation(
            format!(
                "Source path '{}' must be an absolute path",
                source_path.display()
            ),
            Some("source_path"),
        ));
    }
    if raw.split(['/', '\\']).any(|seg| seg == "..")
        || source_path
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CoreError::validation(
            "source_path must not contain '..' traversal segments",
            Some("source_path"),
        ));
    }

    let check_path = source_path.to_path_buf();
    let check_data_dir = data_dir.map(Path::to_path_buf);
    tokio::task::spawn_blocking(move || {
        if is_forbidden_system_path(&check_path) {
            return Err(CoreError::validation(
                format!(
                    "Importing from protected system path '{}' is not permitted",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }
        reject_ancestor_symlinks_for_field(&check_path, "source_path")?;
        if let Some(ref dd) = check_data_dir
            && is_within_data_dir(&check_path, dd)
        {
            return Err(CoreError::validation(
                format!(
                    "Importing files from Marquee's data directory '{}' is not permitted",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }

        let src_meta = std::fs::symlink_metadata(&check_path).map_err(|e| {
            CoreError::validation(
                format!(
                    "Source file '{}' is not accessible: {e}",
                    check_path.display()
                ),
                Some("source_path"),
            )
        })?;
        if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
            return Err(CoreError::validation(
                format!(
                    "Source path '{}' must be an existing regular file",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }
        if src_meta.len() == 0 {
            return Err(CoreError::validation(
                format!(
                    "Source file '{}' is empty (0 bytes) and cannot be imported",
                    check_path.display()
                ),
                Some("source_path"),
            ));
        }

        if let Ok(canon) = std::fs::canonicalize(&check_path) {
            if is_forbidden_system_path(&canon) {
                return Err(CoreError::validation(
                    format!(
                        "Importing from protected system path '{}' is not permitted",
                        check_path.display()
                    ),
                    Some("source_path"),
                ));
            }
            if let Some(ref dd) = check_data_dir
                && is_within_data_dir(&canon, dd)
            {
                return Err(CoreError::validation(
                    format!(
                        "Importing files from Marquee's data directory '{}' is not permitted",
                        check_path.display()
                    ),
                    Some("source_path"),
                ));
            }
        }

        Ok(i64::try_from(src_meta.len()).unwrap_or(i64::MAX))
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("source path check panicked: {e}")))?
}

pub(super) fn resolve_matched_episodes(
    ctx: &TargetImportContext,
    episode_ids: &[EpisodeId],
) -> Result<(Vec<i64>, Vec<episodes::Model>), CoreError> {
    let ep_ids_raw: Vec<i64> = episode_ids
        .iter()
        .map(|e| e.as_i64())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    if ctx.media_item.media_type == "movie" {
        if !ep_ids_raw.is_empty() {
            return Err(CoreError::validation(
                "Movie imports cannot specify episode_ids",
                Some("episode_ids"),
            ));
        }
        return Ok((ep_ids_raw, Vec::new()));
    }

    if ep_ids_raw.is_empty() {
        return Err(CoreError::validation(
            "Series/anime imports must specify at least one episode_id",
            Some("episode_ids"),
        ));
    }
    let by_id: HashMap<i64, &episodes::Model> =
        ctx.item_episodes.iter().map(|e| (e.id, e)).collect();
    let mut matched = Vec::with_capacity(ep_ids_raw.len());
    for eid in &ep_ids_raw {
        let Some(ep) = by_id.get(eid) else {
            return Err(CoreError::validation(
                format!(
                    "Episode {} does not belong to media item {}",
                    eid, ctx.media_item.id
                ),
                Some("episode_ids"),
            ));
        };
        matched.push((*ep).clone());
    }
    matched.sort_by_key(|e| (e.season_number, e.episode_number, e.id));
    Ok((ep_ids_raw, matched))
}

pub(super) fn collect_superseded_entries(
    ctx: &TargetImportContext,
    ep_ids_raw: &[i64],
    replace_existing: bool,
) -> Vec<(i64, String)> {
    if !replace_existing {
        return Vec::new();
    }
    if ctx.media_item.media_type == "movie" {
        return ctx
            .existing_files
            .iter()
            .map(|f| (f.id, f.relative_path.clone()))
            .collect();
    }
    let req_ep_set: HashSet<i64> = ep_ids_raw.iter().copied().collect();
    let mut superseded: Vec<(i64, String)> = Vec::new();
    let mut superseded_ids: HashSet<i64> = HashSet::new();
    for f in &ctx.existing_files {
        let Some(eps) = ctx.file_ep_map.get(&f.id) else {
            continue;
        };
        if eps.is_empty() || !eps.iter().any(|id| req_ep_set.contains(id)) {
            continue;
        }
        // Exclude already-superseded files so two overlapping multi-ep files never mutually
        // justify deleting each other and destroying an uncovered episode.
        let other_covered: HashSet<i64> = ctx
            .existing_files
            .iter()
            .filter(|other| other.id != f.id && !superseded_ids.contains(&other.id))
            .flat_map(|other| ctx.file_ep_map.get(&other.id).into_iter().flatten().copied())
            .collect();
        if eps
            .iter()
            .all(|id| req_ep_set.contains(id) || other_covered.contains(id))
        {
            superseded_ids.insert(f.id);
            superseded.push((f.id, f.relative_path.clone()));
        }
    }
    superseded
}

pub(super) fn resolve_transfer_mode(mode: ImportMode, use_hardlinks: bool) -> TransferMode {
    match mode {
        ImportMode::Auto => {
            if use_hardlinks {
                TransferMode::HardlinkOrCopy
            } else {
                TransferMode::Move
            }
        }
        ImportMode::HardlinkOrCopy => TransferMode::HardlinkOrCopy,
        ImportMode::Copy => TransferMode::Copy,
        ImportMode::Move => TransferMode::Move,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProbeVerdictError {
    Corrupt(&'static str),
    Transient(String),
}

pub(super) fn evaluate_ffprobe_verdict(
    res: Result<ProbedMediaInfo, ProbeError>,
) -> Result<Option<ProbedMediaInfo>, ProbeVerdictError> {
    match res {
        Ok(info) => {
            if info.video_codec.is_none() || info.resolution.is_none() {
                Err(ProbeVerdictError::Corrupt(
                    "ffprobe found no playable video stream (corrupt or audio-only file)",
                ))
            } else {
                Ok(Some(info))
            }
        }
        Err(ProbeError::NotInstalled) => Ok(None),
        Err(ProbeError::CorruptOrUnplayable { .. }) => Err(ProbeVerdictError::Corrupt(
            "failed ffprobe media verification (corrupt, truncated, or unplayable video)",
        )),
        Err(
            err @ (ProbeError::Timeout
            | ProbeError::OutputTooLarge
            | ProbeError::Io(_)
            | ProbeError::NotARegularFile),
        ) => Err(ProbeVerdictError::Transient(err.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn validate_source_file_rejects_zero_byte_files() {
        let tmp = tempfile::tempdir().unwrap();
        let empty_file = tmp.path().join("Empty.Movie.2025.mkv");
        std::fs::write(&empty_file, b"").unwrap();

        let err = validate_source_file(&empty_file, None).await.unwrap_err();
        assert!(
            matches!(err, CoreError::Validation { .. }),
            "expected validation error for 0-byte file, got {err:?}"
        );
        assert!(err.to_string().contains("0 bytes"));

        let non_empty = tmp.path().join("Valid.Movie.2025.mkv");
        std::fs::write(&non_empty, b"video").unwrap();
        assert_eq!(validate_source_file(&non_empty, None).await.unwrap(), 5);
    }

    #[test]
    fn evaluate_ffprobe_verdict_distinguishes_missing_binary_transient_and_corrupt_media() {
        assert!(
            evaluate_ffprobe_verdict(Err(ProbeError::NotInstalled))
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::Timeout)),
            Err(ProbeVerdictError::Transient(_))
        ));
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::OutputTooLarge)),
            Err(ProbeVerdictError::Transient(_))
        ));
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::Io("EBUSY".into()))),
            Err(ProbeVerdictError::Transient(_))
        ));
        assert!(matches!(
            evaluate_ffprobe_verdict(Err(ProbeError::CorruptOrUnplayable {
                exit_code: Some(1),
                reason: "bad container".into(),
            })),
            Err(ProbeVerdictError::Corrupt(_))
        ));
        let zero_res = ProbedMediaInfo {
            video_codec: Some("HEVC".to_string()),
            resolution: None,
            ..Default::default()
        };
        assert!(matches!(
            evaluate_ffprobe_verdict(Ok(zero_res)),
            Err(ProbeVerdictError::Corrupt(_))
        ));
        let no_video = ProbedMediaInfo {
            audio_codec: Some("AAC".to_string()),
            ..Default::default()
        };
        assert!(matches!(
            evaluate_ffprobe_verdict(Ok(no_video)),
            Err(ProbeVerdictError::Corrupt(_))
        ));
        let valid = ProbedMediaInfo {
            resolution: Some("1080p".to_string()),
            video_codec: Some("HEVC".to_string()),
            ..Default::default()
        };
        assert!(evaluate_ffprobe_verdict(Ok(valid)).unwrap().is_some());
    }

    #[test]
    fn collect_superseded_entries_handles_multi_ep_covered_by_other_files() {
        use chrono::Utc;
        use marquee_db::entities::{media_files, media_items, root_folders, version_targets};

        let now = Utc::now().fixed_offset();
        let make_file = |id: i64, path: &str| media_files::Model {
            id,
            version_target_id: 1,
            relative_path: path.to_string(),
            size_bytes: 1000,
            resolution: Some("1080p".into()),
            video_codec: None,
            hdr_format: None,
            audio_codec: None,
            audio_channels: None,
            audio_languages: None,
            subtitle_languages: None,
            release_group: None,
            quality_source: None,
            quality_tier: None,
            custom_format_score: None,
            edition: None,
            original_filename: None,
            indexer_flags_json: None,
            revision: None,
            part_number: None,
            media_info_json: None,
            discovered_at: now,
        };
        let base_ctx = |files: Vec<media_files::Model>, file_ep_map| TargetImportContext {
            target: version_targets::Model {
                id: 1,
                media_item_id: 1,
                library_id: 1,
                root_folder_id: 1,
                label: "Default".into(),
                folder_path: "Show".into(),
                quality_profile_id: None,
                monitored: true,
                monitor_preset: "all".into(),
                monitor_new_items: "all".into(),
                edition: None,
                preferred_language: None,
                minimum_availability: "released".into(),
                use_season_folders: true,
                source_kind: "manual".into(),
                file_count: files.len() as i32,
                total_size_bytes: 0,
                monitored_episode_count: 2,
                available_episode_count: 2,
                missing_monitored_count: 0,
                best_resolution: None,
                best_hdr: None,
                cutoff_met: false,
                last_searched_at: None,
                routing_mode: "manual".into(),
                routed_by_rule_id: None,
                created_at: now,
                updated_at: now,
            },
            root_folder: root_folders::Model {
                id: 1,
                library_id: 1,
                path: "/tv".into(),
                is_default: true,
                created_at: now,
            },
            media_item: media_items::Model {
                id: 1,
                media_type: "series".into(),
                title: "Show".into(),
                original_title: None,
                sort_title: "show".into(),
                year: Some(2025),
                overview: None,
                status: "continuing".into(),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: Some(45),
                content_rating: None,
                tmdb_rating: None,
                tmdb_votes: None,
                imdb_rating: None,
                imdb_votes: None,
                original_language: None,
                collection_id: None,
                last_metadata_sync_at: None,
                metadata_refresh_failed_at: None,
                created_at: now,
                updated_at: now,
            },
            series_detail: None,
            is_anime_content: false,
            collection_name: None,
            original_title: None,
            external_ids: vec![],
            item_episodes: Vec::new(),
            existing_files: files,
            file_ep_map,
            sibling_target_count: 1,
        };

        // Combined S01E01E02 (file 1 -> [10, 20]), importing E01 alone -> keep file 1.
        let mut map1 = HashMap::new();
        map1.insert(1, vec![10, 20]);
        let ctx1 = base_ctx(vec![make_file(1, "S01E01E02.mkv")], map1);
        assert!(collect_superseded_entries(&ctx1, &[10], true).is_empty());

        // Combined S01E01E02 (file 1 -> [10, 20]) + E01 already covered by file 2 -> [10]; importing E02 supersedes file 1.
        let mut map2 = HashMap::new();
        map2.insert(1, vec![10, 20]);
        map2.insert(2, vec![10]);
        let ctx2 = base_ctx(
            vec![make_file(1, "S01E01E02.mkv"), make_file(2, "S01E01.mkv")],
            map2,
        );
        assert_eq!(
            collect_superseded_entries(&ctx2, &[20], true),
            vec![(1, "S01E01E02.mkv".to_string())]
        );

        // Two overlapping multi-ep files covering [10, 20]; importing [10] must only supersede ONE
        // so episode 20 remains covered by the surviving file.
        let mut map3 = HashMap::new();
        map3.insert(1, vec![10, 20]);
        map3.insert(2, vec![10, 20]);
        let ctx3 = base_ctx(
            vec![
                make_file(1, "S01E01E02.a.mkv"),
                make_file(2, "S01E01E02.b.mkv"),
            ],
            map3,
        );
        assert_eq!(collect_superseded_entries(&ctx3, &[10], true).len(), 1);
    }
}
