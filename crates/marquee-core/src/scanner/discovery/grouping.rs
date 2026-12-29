//! Grouping discovered video files into movie, multi-part, multi-version, or show candidates.
//!
//! Owns `group_discovered_candidates`, `are_same_movie_parts`, and `format_resolution_label`.
//! Does *not* perform filesystem I/O (`discovery::walk`) or episode matching (`discovery::episode_match`).
//! Invariant: when a parent directory already owns a standalone movie file (`owned_standalone_parents`),
//! newly discovered sibling files are emitted as standalone multi-version candidates rather than
//! claiming the entire parent directory.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use marquee_domain::{MediaType, RootFolderId};

use super::super::tmdb_match::normalize_match_title;
use super::super::types::{DiscoveredCandidate, UnmatchedFile};
use super::episode_match::extract_movie_part_number;

fn strip_part_tokens(norm_title: &str) -> String {
    let toks: Vec<&str> = norm_title.split_whitespace().collect();
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        let tok = toks[i];
        let mut skipped = false;
        for prefix in ["cd", "part", "pt", "disc", "disk"] {
            if let Some(rest) = tok.strip_prefix(prefix) {
                if !rest.is_empty()
                    && rest.chars().all(|c| c.is_ascii_digit())
                    && rest.parse::<u32>().is_ok_and(|n| (1..=9).contains(&n))
                {
                    skipped = true;
                    i += 1;
                    break;
                }
                if rest.is_empty()
                    && let Some(next) = toks.get(i + 1)
                    && next.chars().all(|c| c.is_ascii_digit())
                    && next.parse::<u32>().is_ok_and(|n| (1..=9).contains(&n))
                {
                    skipped = true;
                    i += 2;
                    break;
                }
            }
        }
        if !skipped {
            out.push(tok);
            i += 1;
        }
    }
    out.join(" ")
}

fn are_same_movie_parts(files: &[UnmatchedFile]) -> bool {
    if files.len() < 2 {
        return false;
    }
    let mut part_nums = HashSet::with_capacity(files.len());
    let mut years = HashSet::new();
    let mut base_title: Option<String> = None;

    for f in files {
        let leaf = f.relative_path.rsplit('/').next().unwrap_or(&f.relative_path);
        let Some(part_num) = extract_movie_part_number(leaf) else {
            return false;
        };
        if !part_nums.insert(part_num) {
            return false;
        }
        if let Some(y) = f.parsed_year {
            years.insert(y);
            if years.len() > 1 {
                return false;
            }
        }
        let norm = normalize_match_title(&f.parsed_title);
        let stripped = strip_part_tokens(&norm);
        if stripped.is_empty() {
            return false;
        }
        match &base_title {
            Some(prev) if *prev != stripped => return false,
            None => base_title = Some(stripped),
            _ => {}
        }
    }
    true
}

pub(in crate::scanner) fn format_resolution_label(resolution: Option<&str>) -> Option<&'static str> {
    let res = resolution?.trim().to_ascii_lowercase();
    match res.as_str() {
        "2160p" | "4k" | "uhd" => Some("4K"),
        "1080p" => Some("1080p"),
        "720p" => Some("720p"),
        "576p" | "480p" | "sd" => Some("SD"),
        _ => None,
    }
}

pub(in crate::scanner) fn group_discovered_candidates(
    root_folder_id: RootFolderId,
    rf_path: &Path,
    media_type: MediaType,
    found: Vec<UnmatchedFile>,
    owned_standalone_parents: &HashSet<PathBuf>,
    unmatched_out: &mut Vec<UnmatchedFile>,
) -> Vec<DiscoveredCandidate> {
    let mut out = Vec::new();
    if media_type != MediaType::Movie {
        let mut grouped: BTreeMap<String, Vec<UnmatchedFile>> = BTreeMap::new();
        for uf in found {
            if let Some((first_segment, _rest)) = uf.relative_path.split_once('/') {
                grouped
                    .entry(first_segment.to_string())
                    .or_default()
                    .push(uf);
            } else {
                unmatched_out.push(uf);
            }
        }
        for (folder_rel, files) in grouped {
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel,
                is_standalone_file: false,
                is_multi_version_sibling: false,
                files,
            });
        }
        return out;
    }

    let rf_canon = std::fs::canonicalize(rf_path).unwrap_or_else(|_| rf_path.to_path_buf());
    let mut by_parent: BTreeMap<String, Vec<UnmatchedFile>> = BTreeMap::new();
    for uf in found {
        let parent = uf
            .relative_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        by_parent.entry(parent).or_default().push(uf);
    }

    for (parent_dir, files) in by_parent {
        if parent_dir.is_empty() {
            for uf in files {
                out.push(DiscoveredCandidate {
                    root_folder_id,
                    folder_rel: uf.relative_path.clone(),
                    is_standalone_file: true,
                    is_multi_version_sibling: false,
                    files: vec![uf],
                });
            }
            continue;
        }

        let parent_has_owned_standalone =
            owned_standalone_parents.contains(&rf_canon.join(&parent_dir))
                || owned_standalone_parents.contains(&rf_path.join(&parent_dir));

        if !parent_has_owned_standalone && files.len() == 1 {
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel: parent_dir,
                is_standalone_file: false,
                is_multi_version_sibling: false,
                files,
            });
            continue;
        }

        if !parent_has_owned_standalone && are_same_movie_parts(&files) {
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel: parent_dir,
                is_standalone_file: false,
                is_multi_version_sibling: false,
                files,
            });
            continue;
        }

        let mut title_counts: HashMap<(String, Option<i32>), usize> = HashMap::new();
        for f in &files {
            let key = normalize_match_title(&f.parsed_title);
            if !key.is_empty() {
                *title_counts.entry((key, f.parsed_year)).or_insert(0) += 1;
            }
        }
        for uf in files {
            let title_key = normalize_match_title(&uf.parsed_title);
            let is_sibling = parent_has_owned_standalone
                || title_counts
                    .get(&(title_key, uf.parsed_year))
                    .copied()
                    .unwrap_or(0)
                    > 1;
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel: uf.relative_path.clone(),
                is_standalone_file: true,
                is_multi_version_sibling: is_sibling,
                files: vec![uf],
            });
        }
    }

    out
}
