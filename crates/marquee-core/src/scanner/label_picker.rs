//! Version-target label selection and post-probe label refinement for discovered scan items.
//!
//! Owns `pick_target_label` and `refine_newly_scanned_target_label`, honoring `ScanLabelMode`
//! (`Auto`, `LibraryName`, `Default`, `Custom`) while avoiding duplicate labels per
//! `(media_item_id, library_id)`. Does *not* own target creation (`scanner::scan_indexing`) or
//! metadata matching (`scanner::metadata_upsert`).
//! Invariants: reads existing target labels via `ReadDb` and only refines placeholder `"Default"`
//! labels once `ffprobe` resolves real resolution or edition metadata.

use std::collections::HashSet;

use chrono::Utc;
use marquee_db::entities::{media_files, version_targets};
use marquee_domain::{LibraryId, MediaItemId, ScanLabelMode, VersionTargetId};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect};

use crate::error::CoreError;
use crate::targets::UpdateVersionTargetInput;

use super::ScannerService;
use super::discovery::format_resolution_label;
use super::library_scan::LibraryScanContext;
use super::types::LibraryScanReport;

const MAX_LABEL_CHARS: usize = 64;

fn clamp_label_chars(raw: impl AsRef<str>, max_chars: usize) -> String {
    raw.as_ref().trim().chars().take(max_chars).collect()
}

impl ScannerService {
    /// After `scan_target` populates real `ffprobe` / media-file metadata (resolution & edition),
    /// refine a newly discovered target's placeholder `"Default"` (or initial profile-default)
    /// label when the library's `scan_label_mode` prefers a more descriptive label (e.g. `"4K"`,
    /// `"1080p"`, `"Director's Cut"`).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn refine_newly_scanned_target_label(
        &self,
        ctx: &LibraryScanContext,
        target_id: VersionTargetId,
        media_item_id: MediaItemId,
        initial_label: &str,
        initial_edition: Option<&str>,
        initial_profile_label: Option<&str>,
        profile_default_label: Option<&str>,
        best_match_assigned: bool,
        is_multi_version_sibling: bool,
        leaf_hint: &str,
        report: &mut LibraryScanReport,
    ) {
        let can_refine_for_best_match = best_match_assigned
            && profile_default_label.is_some()
            && ctx.scan_label_mode == ScanLabelMode::Auto;
        let initial_was_profile_default = ctx.scan_label_mode == ScanLabelMode::Auto
            && initial_profile_label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|p| clamp_label_chars(p, MAX_LABEL_CHARS).eq_ignore_ascii_case(initial_label));
        if initial_label != "Default"
            && !can_refine_for_best_match
            && !initial_was_profile_default
        {
            return;
        }
        if ctx.scan_label_mode == ScanLabelMode::Default && !is_multi_version_sibling {
            return;
        }

        let (probed_resolution, probed_edition) = {
            let conn = self.db.read().conn();
            let target_row = version_targets::Entity::find_by_id(target_id.as_i64())
                .one(conn)
                .await
                .ok()
                .flatten();
            let res = target_row.as_ref().and_then(|t| t.best_resolution.clone());
            let mut ed = target_row
                .as_ref()
                .and_then(|t| t.edition.clone())
                .or_else(|| initial_edition.map(ToString::to_string));
            if ed.is_none()
                && let Ok(editions) = media_files::Entity::find()
                    .select_only()
                    .column(media_files::Column::Edition)
                    .filter(media_files::Column::VersionTargetId.eq(target_id.as_i64()))
                    .filter(media_files::Column::Edition.is_not_null())
                    .into_tuple::<Option<String>>()
                    .all(conn)
                    .await
            {
                ed = editions.into_iter().flatten().next();
            }
            (res, ed)
        };

        if probed_resolution.is_none()
            && probed_edition.is_none()
            && !can_refine_for_best_match
        {
            return;
        }

        let Ok(refined) = self
            .pick_target_label(
                media_item_id,
                LibraryId::new(ctx.library.id),
                &ctx.library.name,
                ctx.scan_label_mode,
                ctx.library.scan_custom_label.as_deref(),
                probed_edition.as_deref(),
                probed_resolution.as_deref(),
                profile_default_label,
                is_multi_version_sibling,
                leaf_hint,
                Some(target_id),
            )
            .await
        else {
            return;
        };

        if refined == initial_label {
            return;
        }

        if let Err(err) = self
            .targets
            .update_target(
                target_id,
                UpdateVersionTargetInput {
                    label: Some(refined.clone()),
                    edition: if initial_edition.is_none() && probed_edition.is_some() {
                        Some(probed_edition)
                    } else {
                        None
                    },
                    suppress_auto_move: true,
                    ..Default::default()
                },
            )
            .await
        {
            tracing::warn!(
                library_id = ctx.library.id,
                target_id = %target_id,
                refined_label = %refined,
                error = %err,
                "failed refining newly scanned target label after probe"
            );
            report.warnings.push(format!(
                "Failed refining label for target {target_id}: {err}"
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn pick_target_label(
        &self,
        media_item_id: MediaItemId,
        library_id: LibraryId,
        library_name: &str,
        mode: ScanLabelMode,
        custom_label: Option<&str>,
        edition: Option<&str>,
        resolution: Option<&str>,
        profile_default_label: Option<&str>,
        is_multi_version_sibling: bool,
        leaf_hint: &str,
        exclude_target_id: Option<VersionTargetId>,
    ) -> Result<String, CoreError> {
        let existing_labels: Vec<String> = {
            let conn = self.db.read().conn();
            let mut q = version_targets::Entity::find()
                .select_only()
                .column(version_targets::Column::Label)
                .filter(version_targets::Column::MediaItemId.eq(media_item_id.as_i64()))
                .filter(version_targets::Column::LibraryId.eq(library_id.as_i64()));
            if let Some(ex_id) = exclude_target_id {
                q = q.filter(version_targets::Column::Id.ne(ex_id.as_i64()));
            }
            q.into_tuple().all(conn).await?
        };
        let has_existing = !existing_labels.is_empty();
        let used: HashSet<String> = existing_labels
            .into_iter()
            .map(|l| l.to_ascii_lowercase())
            .collect();

        let clean_edition = edition.map(str::trim).filter(|s| !s.is_empty());
        let clean_library = library_name.trim();
        let clean_custom = custom_label.map(str::trim).filter(|s| !s.is_empty());
        let clean_profile = profile_default_label
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let res_label = format_resolution_label(resolution);

        let mut preferred_candidates: Vec<String> = Vec::new();
        match mode {
            ScanLabelMode::Auto => {
                // Lead with Edition (permanent identity); disambiguate with profile default label
                // or resolution when needed.
                if let Some(ed) = clean_edition {
                    if has_existing || is_multi_version_sibling {
                        if let Some(pl) = clean_profile {
                            preferred_candidates.push(format!("{ed} {pl}"));
                        }
                        if let Some(rl) = res_label {
                            preferred_candidates.push(format!("{ed} {rl}"));
                        }
                    }
                    preferred_candidates.push(ed.to_string());
                    if let Some(pl) = clean_profile {
                        preferred_candidates.push(format!("{ed} {pl}"));
                    }
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                }
                if let Some(pl) = clean_profile {
                    preferred_candidates.push(pl.to_string());
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                }
                if let (Some(pl), Some(rl)) = (clean_profile, res_label)
                    && !pl.eq_ignore_ascii_case(rl)
                {
                    preferred_candidates.push(format!("{pl} {rl}"));
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::LibraryName => {
                if let Some(ed) = clean_edition {
                    preferred_candidates.push(ed.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                    if !clean_library.is_empty() {
                        preferred_candidates.push(format!("{clean_library} ({ed})"));
                    }
                }
                if !clean_library.is_empty() {
                    preferred_candidates.push(clean_library.to_string());
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                    if !clean_library.is_empty() {
                        preferred_candidates.push(format!("{clean_library} {rl}"));
                    }
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::Default => {
                // Conservative: keep "Default" on single-version theatrical titles; only
                // disambiguate explicit editions and multi-version siblings.
                if let Some(ed) = clean_edition {
                    preferred_candidates.push(ed.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{ed} {rl}"));
                    }
                }
                if (has_existing || is_multi_version_sibling)
                    && let Some(rl) = res_label
                {
                    preferred_candidates.push(rl.to_string());
                }
                if !has_existing && clean_edition.is_none() && !is_multi_version_sibling {
                    preferred_candidates.push("Default".to_string());
                }
                if let Some(rl) = res_label {
                    preferred_candidates.push(rl.to_string());
                }
                preferred_candidates.push("Default".to_string());
            }
            ScanLabelMode::Custom => {
                if let Some(custom) = clean_custom {
                    if let Some(ed) = clean_edition {
                        preferred_candidates.push(format!("{custom} ({ed})"));
                        preferred_candidates.push(ed.to_string());
                        if let Some(rl) = res_label {
                            preferred_candidates.push(format!("{custom} ({ed} {rl})"));
                            preferred_candidates.push(format!("{ed} {rl}"));
                        }
                    }
                    preferred_candidates.push(custom.to_string());
                    if let Some(rl) = res_label {
                        preferred_candidates.push(format!("{custom} {rl}"));
                        preferred_candidates.push(rl.to_string());
                    }
                } else {
                    if let Some(ed) = clean_edition {
                        preferred_candidates.push(ed.to_string());
                    }
                    if let Some(rl) = res_label {
                        preferred_candidates.push(rl.to_string());
                    }
                }
                preferred_candidates.push("Default".to_string());
            }
        }

        for candidate in &preferred_candidates {
            let clamped = clamp_label_chars(candidate, MAX_LABEL_CHARS);
            if !clamped.is_empty() && !used.contains(&clamped.to_ascii_lowercase()) {
                return Ok(clamped);
            }
        }

        let clean_leaf: String = leaf_hint.chars().take(48).collect();
        if !clean_leaf.is_empty() && !used.contains(&clean_leaf.to_ascii_lowercase()) {
            return Ok(clean_leaf);
        }

        let base = clean_edition
            .or((mode == ScanLabelMode::Custom)
                .then_some(clean_custom)
                .flatten())
            .or((mode == ScanLabelMode::Auto)
                .then_some(clean_profile)
                .flatten())
            .or(res_label)
            .or(
                (mode == ScanLabelMode::LibraryName && !clean_library.is_empty())
                    .then_some(clean_library),
            )
            .unwrap_or("Default");
        for idx in 2..=999 {
            let suffix = format!(" #{idx}");
            let base_clamped =
                clamp_label_chars(base, MAX_LABEL_CHARS.saturating_sub(suffix.chars().count()));
            let candidate = format!("{base_clamped}{suffix}");
            if !used.contains(&candidate.to_ascii_lowercase()) {
                return Ok(candidate);
            }
        }
        let suffix = format!(" ({})", Utc::now().timestamp());
        let base_clamped =
            clamp_label_chars(base, MAX_LABEL_CHARS.saturating_sub(suffix.chars().count()));
        Ok(format!("{base_clamped}{suffix}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_label_chars_bounds_multibyte_and_suffix() {
        let long = format!("{} — Extended", "É".repeat(60));
        let clamped = clamp_label_chars(long, MAX_LABEL_CHARS);
        assert_eq!(clamped.chars().count(), MAX_LABEL_CHARS);
        let suffix = " #2";
        let with_suffix = format!(
            "{}{suffix}",
            clamp_label_chars("A".repeat(64), MAX_LABEL_CHARS - suffix.chars().count())
        );
        assert_eq!(with_suffix.chars().count(), MAX_LABEL_CHARS);
    }
}
