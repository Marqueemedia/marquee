//! Scoped target, root-folder, and routing resolution queries for Arr v3 media handlers.
//!
//! Owns batched target/item loading (`load_target_detail_and_item_map`), indexed episode-to-target
//! lookup (`find_scoped_episode_target`), `list_scoped_targets`, and root-folder/routing resolution.
//! Does *not* own HTTP handlers or JSON serialization (`mappers.rs`).
//! Invariant: enforces `ArrScope` library and media-type boundaries; uses batched `marquee-core` reads.

use std::collections::{HashMap, HashSet};

use marquee_core::{
    AppRuntime, EvaluateRoutingInput, LibraryView, MediaItemDetail, PageRequest, TargetListFilter,
    VersionTargetDetail,
};
use marquee_domain::{
    EpisodeId, LibraryId, MediaType, QualityProfileId, RootFolderId, RoutingMode, RoutingRuleId,
    RoutingStage, TagId, VersionTargetId,
};

use super::formatting::root_folder_path_map;
use crate::{ArrError, ArrScope};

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
