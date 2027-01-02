//! Scoped target, root-folder, and routing resolution queries for Arr v3 media handlers.
//!
//! Owns batched target/item loading (`load_target_detail_and_item_map`), indexed episode-to-target
//! lookup (`find_scoped_episode_target`), `list_scoped_targets`, and root-folder/routing resolution.
//! Does *not* own HTTP handlers or JSON serialization (`mappers.rs`).
//! Invariant: enforces `ArrScope` library and media-type boundaries; uses batched `marquee-core` reads.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use marquee_core::{
    AppRuntime, EvaluateRoutingInput, LibraryView, MediaItemDetail, PageRequest, TargetListFilter,
    VersionTargetDetail,
};
use marquee_domain::{
    EpisodeId, LibraryId, MediaType, MinimumAvailability, QualityProfileId, RootFolderId,
    RoutingMode, RoutingRuleId, RoutingStage, TagId, VersionTargetId, VirtualMediaType,
};

use super::formatting::root_folder_path_map;
use crate::{ArrError, ArrScope, parse_strict_positive_i64_array};

pub(crate) const MAX_MEDIA_TAG_IDS: usize = 128;

pub(crate) async fn load_target_detail_and_item_map(
    runtime: &AppRuntime,
    target_ids: impl IntoIterator<Item = VersionTargetId>,
) -> Result<(HashMap<i64, (VersionTargetDetail, MediaItemDetail)>, HashMap<i64, String>), ArrError> {
    let unique_ids: Vec<VersionTargetId> = target_ids
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if unique_ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let libs = runtime.libraries.list().await?;
    let rf_map = root_folder_path_map(&libs);
    let pairs = runtime
        .targets
        .load_arr_targets_batch(&unique_ids, true)
        .await?;
    let mut out = HashMap::with_capacity(pairs.len());
    for (detail, item) in pairs {
        out.insert(detail.summary.id.as_i64(), (detail, item));
    }
    Ok((out, rf_map))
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
    let resolve_profile_label = |lib_id: LibraryId| {
        let runtime = runtime.clone();
        let item_id = item.id;
        async move {
            runtime
                .targets
                .resolve_default_label_for_new_target(
                    item_id,
                    lib_id,
                    quality_profile_id,
                    true,
                    marquee_domain::SourceKind::Manual,
                )
                .await
                .ok()
                .flatten()
        }
    };

    // Library-scoped endpoints (`/arr/library/{id}/api/v3/*`) always honor the explicit library
    // and pin the target so routing rules never override explicit library-scoped callers.
    if matches!(scope, ArrScope::Library(_)) {
        let (lib_id, rf_id, root_path) =
            resolve_scoped_root_folder(runtime, scope, media_type, req_root).await?;
        let label = resolve_profile_label(lib_id)
            .await
            .unwrap_or_else(|| "Default".to_string());
        return Ok((
            lib_id,
            rf_id,
            root_path,
            label,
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
        let label = if let Some(rule_lbl) = eval_out.evaluation.default_label {
            rule_lbl
        } else if let Some(prof_lbl) = resolve_profile_label(dest_lib_id).await {
            prof_lbl
        } else {
            eval_out
                .resolved_label
                .unwrap_or_else(|| "Default".to_string())
        };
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
    let label = resolve_profile_label(lib_id)
        .await
        .unwrap_or_else(|| "Default".to_string());
    Ok((
        lib_id,
        rf_id,
        root_path,
        label,
        RoutingMode::Auto,
        None,
    ))
}

pub(crate) async fn resolve_scoped_root_folder(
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
        return Err(ArrError::bad_request(format!(
            "Root folder '{req_path}' does not exist in this Arr scope"
        )));
    }

    let mut prioritized = matching_libs;
    prioritized.sort_by_key(|l| {
        std::cmp::Reverse((l.media_type == wanted_media_type, l.enabled, l.is_default))
    });
    for l in &prioritized {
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
    let matches = runtime
        .targets
        .find_targets_for_episode_ids(&[episode_id], scope.library_id())
        .await?;
    for (_, tid, lib_id, media_type) in matches {
        if !matches!(media_type, MediaType::Series | MediaType::Anime)
            || !scope.allows_library(lib_id, media_type)
        {
            continue;
        }
        let detail = runtime.targets.get_target(tid).await?;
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

/// Validates explicit Arr `path` / `rootFolderPath` / `folder` inputs before mutating catalog rows.
/// Rejects control chars, `..` traversal, out-of-scope `path`, and `path == rootFolderPath`.
pub(crate) async fn validate_arr_path_and_folder(
    runtime: &AppRuntime,
    scope: ArrScope,
    media_type: MediaType,
    raw_req_root: Option<&str>,
    raw_path: Option<&str>,
    raw_folder: Option<&str>,
) -> Result<(Option<String>, Option<String>), ArrError> {
    let check_unsafe = |val: &str, field: &str| -> Result<(), ArrError> {
        if val.chars().any(char::is_control)
            || val.split(['/', '\\']).any(|seg| seg == ".." || seg == ".")
            || val.starts_with("\\\\")
            || val.starts_with("//")
        {
            return Err(ArrError::bad_request(format!(
                "Invalid '{field}': control characters, UNC paths, '.' and '..' segments are not allowed"
            )));
        }
        Ok(())
    };
    let is_abs_like = |val: &str| -> bool {
        let b = val.as_bytes();
        val.starts_with('/')
            || val.starts_with('\\')
            || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
    };

    if let Some(root) = raw_req_root {
        check_unsafe(root, "rootFolderPath")?;
    }
    if let Some(folder) = raw_folder {
        check_unsafe(folder, "folder")?;
        if is_abs_like(folder) {
            if let Some(root) = raw_req_root {
                let root_norm = root.trim_end_matches(['/', '\\']);
                let folder_norm = folder.trim_end_matches(['/', '\\']);
                let rel_ok = folder_norm
                    .strip_prefix(root_norm)
                    .and_then(|s| s.strip_prefix('/').or_else(|| s.strip_prefix('\\')))
                    .is_some_and(|s| !s.trim_matches(['/', '\\']).is_empty());
                if !rel_ok {
                    return Err(ArrError::bad_request(
                        "'folder' must be a subdirectory inside 'rootFolderPath'",
                    ));
                }
            } else {
                let matched = derive_root_and_folder_from_path(runtime, scope, media_type, folder)
                    .await?;
                if !matched.is_some_and(|(_, f)| !f.trim().is_empty()) {
                    return Err(ArrError::bad_request(
                        "'folder' must be a subdirectory inside a configured root folder",
                    ));
                }
            }
        } else if folder.trim_matches(['/', '\\']).is_empty() {
            return Err(ArrError::bad_request(
                "'folder' must be a non-empty subdirectory name",
            ));
        }
    }

    let Some(path_str) = raw_path else {
        return Ok((
            raw_req_root.map(str::to_string),
            raw_folder.map(str::to_string),
        ));
    };
    check_unsafe(path_str, "path")?;

    let (derived_root, derived_folder) = if let Some(root) = raw_req_root {
        let root_norm = root.trim_end_matches(['/', '\\']);
        let path_norm = path_str.trim_end_matches(['/', '\\']);
        let rel = path_norm
            .strip_prefix(root_norm)
            .and_then(|s| s.strip_prefix('/').or_else(|| s.strip_prefix('\\')))
            .map(|s| s.trim_matches(['/', '\\']).to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ArrError::bad_request(
                    "Requested 'path' must be a subdirectory inside 'rootFolderPath'",
                )
            })?;
        (Some(root.to_string()), Some(rel))
    } else {
        let (r, f) = derive_root_and_folder_from_path(runtime, scope, media_type, path_str)
            .await?
            .ok_or_else(|| {
                ArrError::bad_request(
                    "Requested 'path' is outside configured root folders for this Arr scope",
                )
            })?;
        if f.trim().is_empty() {
            return Err(ArrError::bad_request(
                "Requested 'path' must be a subdirectory inside a configured root folder",
            ));
        }
        (Some(r), Some(f))
    };

    let final_folder = raw_folder.map(str::to_string).or(derived_folder);
    Ok((derived_root, final_folder))
}

/// Strictly parses `tags` (rejecting non-arrays, non-int/non-positive entries, `> MAX_MEDIA_TAG_IDS`)
/// and verifies every referenced tag ID exists.
pub(crate) async fn validate_arr_tags_exist(
    runtime: &AppRuntime,
    raw_val: Option<&Value>,
) -> Result<Option<Vec<TagId>>, ArrError> {
    let Some(val) = raw_val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let ids = parse_strict_positive_i64_array(val, "tags", MAX_MEDIA_TAG_IDS)?;
    if ids.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let existing: HashSet<i64> = runtime
        .tags
        .list_basic()
        .await?
        .into_iter()
        .map(|(id, _)| id.as_i64())
        .collect();
    for &id in &ids {
        if !existing.contains(&id) {
            return Err(ArrError::bad_request(format!(
                "Referenced tag {id} does not exist"
            )));
        }
    }
    Ok(Some(ids.into_iter().map(TagId::new).collect()))
}

/// Strictly parses optional `qualityProfileId` (rejecting negative or non-integer values; `0`
/// treated as omitted) and verifies the referenced profile exists and matches `is_movie`.
pub(crate) async fn validate_arr_quality_profile(
    runtime: &AppRuntime,
    raw_val: Option<&Value>,
    is_movie: bool,
) -> Result<Option<QualityProfileId>, ArrError> {
    let Some(val) = raw_val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let id = val
        .as_i64()
        .ok_or_else(|| ArrError::bad_request("'qualityProfileId' must be an integer"))?;
    if id < 0 {
        return Err(ArrError::bad_request(
            "'qualityProfileId' must be a non-negative integer",
        ));
    }
    if id == 0 {
        return Ok(None);
    }
    let qp_id = QualityProfileId::new(id);
    let profile = runtime.quality.get_profile(qp_id).await?;
    let compatible = if is_movie {
        matches!(
            profile.media_type,
            VirtualMediaType::Movie | VirtualMediaType::Any
        )
    } else {
        matches!(
            profile.media_type,
            VirtualMediaType::Series | VirtualMediaType::Anime | VirtualMediaType::Any
        )
    };
    if !compatible {
        return Err(ArrError::bad_request(format!(
            "Quality profile {id} does not match this media type"
        )));
    }
    Ok(Some(qp_id))
}

/// Strictly parses Arr bulk editor `applyTags` (`"add"`, `"remove"`, or `"replace"`).
pub(crate) fn parse_arr_apply_tags(body: &Value) -> Result<&'static str, ArrError> {
    match body.get("applyTags") {
        None | Some(Value::Null) => Ok("add"),
        Some(v) => {
            let raw = v
                .as_str()
                .ok_or_else(|| ArrError::bad_request("'applyTags' must be a string"))?;
            match raw.trim().to_ascii_lowercase().as_str() {
                "add" => Ok("add"),
                "remove" => Ok("remove"),
                "replace" => Ok("replace"),
                _ => Err(ArrError::bad_request(
                    "Invalid 'applyTags'; expected 'add', 'remove', or 'replace'",
                )),
            }
        }
    }
}

/// Strictly parses optional Radarr `minimumAvailability` enum values.
pub(crate) fn parse_arr_min_availability_opt(
    body: &Value,
) -> Result<Option<MinimumAvailability>, ArrError> {
    match body.get("minimumAvailability") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| {
                ArrError::bad_request("'minimumAvailability' must be a string")
            })?;
            match raw.trim().to_ascii_lowercase().as_str() {
                "announced" => Ok(Some(MinimumAvailability::Announced)),
                "incinemas" | "in_cinemas" => Ok(Some(MinimumAvailability::InCinemas)),
                "released" => Ok(Some(MinimumAvailability::Released)),
                _ => Err(ArrError::bad_request(format!(
                    "Invalid 'minimumAvailability' value '{raw}'"
                ))),
            }
        }
    }
}
