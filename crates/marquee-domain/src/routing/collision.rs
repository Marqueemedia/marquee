//! Pure target collision classification, label resolution, and folder disambiguation.
//!
//! Owns `assess_target_collision`, `resolve_proposed_label`, and `sanitize_folder_segment`.
//! Does *not* own routing rule matching (`super::evaluate`) or filesystem moves (`marquee-core`).
//! Invariants: standalone video file paths receive disambiguation suffixes *before* the extension.

use super::{CollisionAssessment, SiblingTargetInfo};
use crate::enums::{CollisionLevel, VersionFolderLayout};
use crate::ids::{RootFolderId, VersionTargetId};

const VIDEO_FILE_EXTENSIONS: &[&str] = &[
    ".mkv", ".mp4", ".avi", ".m4v", ".ts", ".m2ts", ".mov", ".webm", ".wmv", ".mpg", ".mpeg",
    ".iso", ".flv",
];

fn normalize_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn normalize_folder_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

/// Sanitize a single folder segment (removes control chars and path/OS reserved characters).
pub fn sanitize_folder_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "Version".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Resolve a unified proposed target label across dry-run reconciliation and live evaluation.
///
/// When `preserve_explicit` is `true`, a non-empty, non-`"Default"` explicit label wins over
/// `rule_default_label`. Otherwise `rule_default_label` takes precedence over
/// `target_library_name` and `current_or_requested_label`, falling back to `"Default"`.
pub fn resolve_proposed_label(
    rule_default_label: Option<&str>,
    target_library_name: Option<&str>,
    current_or_requested_label: Option<&str>,
    preserve_explicit: bool,
) -> String {
    let rule_lbl = rule_default_label.map(str::trim).filter(|s| !s.is_empty());
    let lib_lbl = target_library_name.map(str::trim).filter(|s| !s.is_empty());
    let curr_lbl = current_or_requested_label
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if preserve_explicit
        && let Some(explicit) = curr_lbl.filter(|l| !l.eq_ignore_ascii_case("default"))
    {
        return explicit.to_string();
    }

    rule_lbl
        .or(lib_lbl)
        .or(curr_lbl)
        .unwrap_or("Default")
        .to_string()
}

fn append_suffix_preserving_extension(base_path: &str, suffix: &str) -> String {
    let lower = base_path.to_ascii_lowercase();
    for ext in VIDEO_FILE_EXTENSIONS {
        if lower.ends_with(ext) && base_path.len() > ext.len() {
            let split_at = base_path.len() - ext.len();
            let (stem, orig_ext) = base_path.split_at(split_at);
            return format!("{stem} {suffix}{orig_ext}");
        }
    }
    format!("{base_path} {suffix}")
}

/// Classify collisions against existing sibling targets in the destination library and suggest
/// disambiguated label / folder path values according to `layout`.
pub fn assess_target_collision(
    existing_siblings: &[SiblingTargetInfo],
    moving_target_id: Option<VersionTargetId>,
    dest_root_folder_id: RootFolderId,
    proposed_folder_path: &str,
    proposed_label: &str,
    proposed_edition: Option<&str>,
    layout: VersionFolderLayout,
) -> CollisionAssessment {
    let siblings: Vec<&SiblingTargetInfo> = existing_siblings
        .iter()
        .filter(|s| moving_target_id.is_none_or(|id| s.version_target_id != id))
        .collect();

    if siblings.is_empty() {
        return CollisionAssessment {
            level: CollisionLevel::None,
            colliding_target_ids: Vec::new(),
            suggested_label: None,
            suggested_folder_path: None,
        };
    }

    let norm_label = normalize_label(proposed_label);
    let norm_folder = normalize_folder_path(proposed_folder_path);
    let norm_edition = proposed_edition
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_ascii_lowercase);

    let mut hard_collisions = Vec::new();
    for sibling in &siblings {
        let same_label = normalize_label(&sibling.label) == norm_label;
        let same_dir = sibling.root_folder_id == dest_root_folder_id
            && normalize_folder_path(&sibling.folder_path) == norm_folder;
        let sibling_edition = sibling
            .edition
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(str::to_ascii_lowercase);
        let same_edition = sibling_edition == norm_edition;

        let is_hard = match layout {
            VersionFolderLayout::SharedFolder => {
                same_label || (same_dir && norm_label == "default" && same_edition)
            }
            VersionFolderLayout::SeparateFolders => same_label || same_dir,
        };

        if is_hard {
            hard_collisions.push(sibling.version_target_id);
        }
    }

    let level = if hard_collisions.is_empty() {
        CollisionLevel::LibrarySibling
    } else {
        CollisionLevel::PathOrLabelCollision
    };

    let label_taken = |candidate: &str| {
        let c = normalize_label(candidate);
        siblings.iter().any(|s| normalize_label(&s.label) == c)
    };
    let trimmed_proposed = proposed_label.trim();
    let clean_edition = proposed_edition.map(str::trim).filter(|e| !e.is_empty());
    let base_label = if trimmed_proposed.is_empty() {
        clean_edition.unwrap_or("Default")
    } else {
        trimmed_proposed
    };
    let default_shared_collision = layout == VersionFolderLayout::SharedFolder
        && level == CollisionLevel::PathOrLabelCollision
        && normalize_label(base_label) == "default";
    let empty_proposed_with_edition_collision =
        trimmed_proposed.is_empty() && clean_edition.is_some() && !hard_collisions.is_empty();

    const MAX_LABEL_CHARS: usize = 64;
    let clamp_with_suffix = |base: &str, suffix: &str| -> String {
        let suffix_len = suffix.chars().count();
        if suffix_len >= MAX_LABEL_CHARS {
            return suffix.chars().take(MAX_LABEL_CHARS).collect::<String>().trim().to_string();
        }
        let max_base = MAX_LABEL_CHARS - suffix_len;
        let truncated_base: String = base.chars().take(max_base).collect::<String>();
        let trimmed_base = truncated_base.trim_end();
        format!("{trimmed_base}{suffix}")
    };

    let suggested_label = if label_taken(base_label) || default_shared_collision {
        let mut candidate = None;
        if let Some(ed) = clean_edition {
            let ed_cand = if normalize_label(base_label) == "default" {
                ed.chars().take(MAX_LABEL_CHARS).collect::<String>().trim().to_string()
            } else {
                clamp_with_suffix(base_label, &format!(" ({ed})"))
            };
            if !ed_cand.is_empty()
                && !label_taken(&ed_cand)
                && normalize_label(&ed_cand) != "default"
            {
                candidate = Some(ed_cand);
            }
        }
        if candidate.is_none() {
            for n in 2..=99 {
                let numbered = clamp_with_suffix(base_label, &format!(" ({n})"));
                if !numbered.is_empty() && !label_taken(&numbered) {
                    candidate = Some(numbered);
                    break;
                }
            }
        }
        candidate
    } else if empty_proposed_with_edition_collision {
        Some(base_label.chars().take(MAX_LABEL_CHARS).collect::<String>().trim().to_string())
    } else {
        None
    };

    let suggested_folder_path = match layout {
        VersionFolderLayout::SharedFolder => None,
        VersionFolderLayout::SeparateFolders => {
            let dir_taken = |candidate: &str| {
                let norm = normalize_folder_path(candidate);
                siblings.iter().any(|s| {
                    s.root_folder_id == dest_root_folder_id
                        && normalize_folder_path(&s.folder_path) == norm
                })
            };
            if dir_taken(proposed_folder_path) {
                let base_dir = proposed_folder_path.trim().trim_end_matches(['/', '\\']);
                let suffix_token = if let Some(ed) =
                    proposed_edition.map(str::trim).filter(|e| !e.is_empty())
                {
                    format!("{{edition-{}}}", sanitize_folder_segment(ed))
                } else {
                    let effective_label = suggested_label.as_deref().unwrap_or(base_label);
                    format!("[{}]", sanitize_folder_segment(effective_label))
                };
                let first = append_suffix_preserving_extension(base_dir, &suffix_token);
                if !dir_taken(&first) {
                    Some(first)
                } else {
                    (2..=99)
                        .map(|n| {
                            append_suffix_preserving_extension(
                                base_dir,
                                &format!("{suffix_token} ({n})"),
                            )
                        })
                        .find(|c| !dir_taken(c))
                }
            } else {
                None
            }
        }
    };

    CollisionAssessment {
        level,
        colliding_target_ids: if hard_collisions.is_empty() {
            siblings.iter().map(|s| s.version_target_id).collect()
        } else {
            hard_collisions
        },
        suggested_label,
        suggested_folder_path,
    }
}
