//! Read-only organize/rename preview computation and case-insensitive collision disambiguation.
//!
//! Owns `compute_organize_preview_items`, `ImportService::preview_organize`, and
//! `ensure_unique_relative_in_set`. Does *not* execute disk renames (`organize::fs_ops`) or DB
//! commits (`organize::mod`).
//! Invariants: pre-seeds fixed/unmatched paths using case-folded keys, preserves stored DB metadata
//! on re-organize, and passes `indexer_flags_json` + `year` + `part_number` into naming/scoring.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use marquee_db::entities::episodes;
use marquee_domain::naming::MediaManagementConfig;
use marquee_domain::parser::is_suspect_release_group;
use marquee_domain::quality::{CompiledRuleset, QualityProfile};
use marquee_domain::{MediaFileId, QualityProfileId, VersionTargetId};
use marquee_integrations::mediainfo::ProbedMediaInfo;

use crate::error::CoreError;
use crate::media_fs::{
    FileScoreExtra, extract_file_metadata_with_extra, load_media_management_config,
};

use super::super::naming::{build_naming_context, render_relative_path_with_part};
use super::super::{ImportService, OrganizePreviewItem, TargetImportContext};

pub(super) fn compute_organize_preview_items(
    cfg: &MediaManagementConfig,
    ctx: &TargetImportContext,
    profile: Option<&QualityProfile>,
    ruleset: &CompiledRuleset,
    bad_groups: &[String],
) -> Vec<OrganizePreviewItem> {
    let ep_map: HashMap<i64, &episodes::Model> =
        ctx.item_episodes.iter().map(|e| (e.id, e)).collect();

    // Pre-seed case-folded keys for unmatched/fixed files so matched files never propose
    // a path already occupied by an unorganized sibling file in the same target.
    let mut used_proposals: HashSet<String> = HashSet::new();
    let mut file_matched_eps: Vec<Vec<episodes::Model>> =
        Vec::with_capacity(ctx.existing_files.len());
    for file in &ctx.existing_files {
        let mut matched_eps: Vec<episodes::Model> = ctx
            .file_ep_map
            .get(&file.id)
            .into_iter()
            .flatten()
            .filter_map(|eid| ep_map.get(eid).copied().cloned())
            .collect();
        matched_eps.sort_by_key(|e| (e.season_number, e.episode_number, e.id));
        if ctx.media_item.media_type != "movie" && matched_eps.is_empty() {
            used_proposals.insert(file.relative_path.to_ascii_lowercase());
        }
        file_matched_eps.push(matched_eps);
    }

    let mut items = Vec::with_capacity(ctx.existing_files.len());

    for (file, matched_eps) in ctx.existing_files.iter().zip(file_matched_eps) {
        if ctx.media_item.media_type != "movie" && matched_eps.is_empty() {
            items.push(OrganizePreviewItem {
                media_file_id: MediaFileId::new(file.id),
                current_relative_path: file.relative_path.clone(),
                proposed_relative_path: file.relative_path.clone(),
                changed: false,
            });
            continue;
        }

        let probed: Option<ProbedMediaInfo> = file
            .media_info_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok());
        let indexer_flags: Vec<String> = file
            .indexer_flags_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        let fallback_name = file
            .original_filename
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&file.relative_path);

        let file_runtime_mins = super::super::import_flow::resolve_import_runtime_mins(
            &matched_eps,
            ctx.media_item.runtime_mins,
        );
        let eff_profile = profile.map(|p| {
            marquee_domain::quality::effective_profile_for_target_language(
                p,
                ctx.target.preferred_language.as_deref(),
            )
        });
        let mut meta = extract_file_metadata_with_extra(
            &file.relative_path,
            Some(fallback_name),
            file.size_bytes,
            file_runtime_mins,
            ctx.media_item.original_language.as_deref(),
            &indexer_flags,
            ctx.media_item.year,
            probed.as_ref(),
            eff_profile.as_deref(),
            Some(ruleset),
            FileScoreExtra {
                community_bad_groups: bad_groups,
                is_anime_content: ctx.is_anime_content,
                is_daily_series: ctx
                    .series_detail
                    .as_ref()
                    .is_some_and(|sd| sd.series_type.eq_ignore_ascii_case("daily")),
                fallback_provenance: None,
            },
        );

        // Preserve stored DB columns when re-organizing a minimal filename that lacks them.
        if meta.quality_source.is_none() {
            meta.quality_source = file.quality_source.clone();
        }
        if meta.release_group.is_none()
            && let Some(ref rg) = file.release_group
            && !is_suspect_release_group(
                rg,
                meta.video_codec.as_deref(),
                meta.audio_codec.as_deref(),
                meta.resolution.as_deref(),
            )
        {
            meta.release_group = Some(rg.clone());
        }
        if meta.edition.is_none() {
            meta.edition = file.edition.clone();
        }
        if meta.revision.is_none() {
            meta.revision = file.revision.clone();
        }

        let naming_ctx = build_naming_context(ctx, &matched_eps, &meta, Some(fallback_name));
        let ext = Path::new(&file.relative_path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mkv");

        let base_rel = render_relative_path_with_part(
            cfg,
            ctx,
            &matched_eps,
            &naming_ctx,
            ext,
            file.part_number,
        );
        let proposed = ensure_unique_relative_in_set(&base_rel, &mut used_proposals);
        let changed = proposed != file.relative_path;

        items.push(OrganizePreviewItem {
            media_file_id: MediaFileId::new(file.id),
            current_relative_path: file.relative_path.clone(),
            proposed_relative_path: proposed,
            changed,
        });
    }

    items
}

impl ImportService {
    pub async fn preview_organize(
        &self,
        target_id: VersionTargetId,
    ) -> Result<Vec<OrganizePreviewItem>, CoreError> {
        let mut cfg = load_media_management_config(&self.config_store).await?;
        // Organize explicitly previews template formatting even if auto-rename on import is disabled.
        cfg.rename_movies = true;
        cfg.rename_episodes = true;

        let ctx = self.load_target_context(target_id).await?;
        let profile = match ctx.target.quality_profile_id {
            Some(pid) => Some(
                self.quality
                    .get_effective_domain_profile(QualityProfileId::new(pid))
                    .await?,
            ),
            None => None,
        };
        let ruleset = self.quality.compiled_ruleset().await?;
        let bad_groups = self.quality.active_bad_groups().await;

        Ok(compute_organize_preview_items(
            &cfg,
            &ctx,
            profile.as_ref(),
            ruleset.as_ref(),
            &bad_groups,
        ))
    }
}

fn ensure_unique_relative_in_set(base_rel: &str, used_lower: &mut HashSet<String>) -> String {
    if used_lower.insert(base_rel.to_ascii_lowercase()) {
        return base_rel.to_string();
    }
    let rel_path = Path::new(base_rel);
    let parent = rel_path.parent();
    let stem = rel_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media");
    let ext = rel_path.extension().and_then(|e| e.to_str());
    for n in 2..=999 {
        let name = match ext {
            Some(e) if !e.is_empty() => format!("{stem} ({n}).{e}"),
            _ => format!("{stem} ({n})"),
        };
        let joined = match parent {
            Some(p) if !p.as_os_str().is_empty() => {
                format!("{}/{name}", p.to_string_lossy().replace('\\', "/"))
            }
            _ => name,
        };
        if used_lower.insert(joined.to_ascii_lowercase()) {
            return joined;
        }
    }
    base_rel.to_string()
}
