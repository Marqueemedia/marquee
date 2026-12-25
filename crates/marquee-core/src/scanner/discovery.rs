//! Filesystem video discovery, candidate grouping, and episode-to-file matching for `scanner`.
//!
//! Owns bounded directory walking (`discover_video_files_in_dir`), multi-part/multi-version movie
//! and show folder grouping (`group_discovered_candidates`), and filename-to-episode matching.
//! Does *not* own DB indexing (`scanner::scan_indexing`) or TMDB lookups (`scanner::tmdb_match`).
//! Invariants: directory walks run on `spawn_blocking`, enforce root confinement (`ensure_within_root`),
//! skip ignored/recycle-bin directories, and bound traversal depth to `MAX_SCAN_DEPTH`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use jwalk::WalkDir;
use marquee_db::entities::episodes;
use marquee_domain::parser::{
    ParsedRelease, extract_bare_episode_number, extract_season_from_folder,
    is_anime_extra_filename, is_video_file, parse_release_name,
};
use marquee_domain::{EpisodeId, MediaType, RootFolderId};

use crate::error::CoreError;
use crate::media_fs::{
    ensure_within_root, is_ignored_dir_name, is_ignored_system_dir_name,
    is_ignored_video_extra_filename, is_within_recycle_bin, normalize_rel_path,
};
use super::MAX_SCAN_DEPTH;
use super::types::{DiscoveredCandidate, DiscoveredVideoFile, UnmatchedFile};

pub(super) fn extract_movie_part_number(file_name: &str) -> Option<u32> {
    let stem = file_name
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(file_name);
    let tokens: Vec<String> = stem
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        for prefix in ["cd", "part", "pt", "disc", "disk"] {
            if let Some(rest) = tok.strip_prefix(prefix) {
                if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                    if let Ok(n) = rest.parse::<u32>()
                        && (1..=9).contains(&n)
                    {
                        return Some(n);
                    }
                } else if rest.is_empty()
                    && let Some(next) = tokens.get(idx + 1)
                    && next.chars().all(|c| c.is_ascii_digit())
                    && let Ok(n) = next.parse::<u32>()
                    && (1..=9).contains(&n)
                {
                    return Some(n);
                }
            }
        }
    }
    None
}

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
        let norm = super::tmdb_match::normalize_match_title(&f.parsed_title);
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

pub(super) fn format_resolution_label(resolution: Option<&str>) -> Option<&'static str> {
    let res = resolution?.trim().to_ascii_lowercase();
    match res.as_str() {
        "2160p" | "4k" | "uhd" => Some("4K"),
        "1080p" => Some("1080p"),
        "720p" => Some("720p"),
        "576p" | "480p" | "sd" => Some("SD"),
        _ => None,
    }
}

pub(super) fn group_discovered_candidates(
    root_folder_id: RootFolderId,
    media_type: MediaType,
    found: Vec<UnmatchedFile>,
    unmatched_out: &mut Vec<UnmatchedFile>,
) -> Vec<DiscoveredCandidate> {
    let mut out = Vec::new();
    if media_type != MediaType::Movie {
        // Series / Anime: group by top-level show folder directly under the root folder.
        let mut grouped: BTreeMap<String, Vec<UnmatchedFile>> = BTreeMap::new();
        for uf in found {
            if let Some((first_segment, _rest)) = uf.relative_path.split_once('/') {
                grouped
                    .entry(first_segment.to_string())
                    .or_default()
                    .push(uf);
            } else {
                // Standalone video file directly inside a series/anime root without a show folder.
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

    // Movies: group by immediate parent directory so nested collection/franchise folders
    // (e.g. `Star Wars Collection/Star Wars (1977)/...`) are discovered as distinct movies.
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
            // Standalone movie files directly in the root folder.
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

        if files.len() == 1 {
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel: parent_dir,
                is_standalone_file: false,
                is_multi_version_sibling: false,
                files,
            });
            continue;
        }

        // Multiple video files inside the same folder:
        // Keep together only if they are genuine multi-part splits (CD1/CD2, Part 1/Part 2) of
        // the exact same movie (distinct part numbers, same base title, non-conflicting years).
        if are_same_movie_parts(&files) {
            out.push(DiscoveredCandidate {
                root_folder_id,
                folder_rel: parent_dir,
                is_standalone_file: false,
                is_multi_version_sibling: false,
                files,
            });
            continue;
        }

        // Otherwise split each video file into its own candidate so both:
        // - flat multi-movie directories (`Collection/MovieA.mkv`, `Collection/MovieB.mkv`), and
        // - Plex/Jellyfin multi-version directories (`Dune (2021)/Dune - 1080p.mkv`, `Dune - 2160p.mkv`)
        // are indexed cleanly as distinct items or distinct version targets.
        let mut title_counts: HashMap<(String, Option<i32>), usize> = HashMap::new();
        for f in &files {
            let key = super::tmdb_match::normalize_match_title(&f.parsed_title);
            if !key.is_empty() {
                *title_counts.entry((key, f.parsed_year)).or_insert(0) += 1;
            }
        }
        for uf in files {
            let title_key = super::tmdb_match::normalize_match_title(&uf.parsed_title);
            let is_sibling = title_counts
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


pub(super) struct DiscoveryOutcome {
    pub(super) files: Vec<DiscoveredVideoFile>,
    pub(super) walk_errors: Vec<String>,
}

pub(super) struct UnmatchedDiscoveryOutcome {
    pub(super) files: Vec<UnmatchedFile>,
    pub(super) hit_cap: bool,
    pub(super) walk_errors: Vec<String>,
}

const MAX_DISCOVERY_WALK_ERRORS: usize = 50;

pub(super) async fn discover_video_files_in_dir(
    root_path: PathBuf,
    target_dir: PathBuf,
    recycle_bin: Option<PathBuf>,
) -> Result<DiscoveryOutcome, CoreError> {
    tokio::task::spawn_blocking(move || {
        let root_canon = std::fs::canonicalize(&root_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing root '{}': {e}",
                root_path.display()
            ))
        })?;
        let target_canon = std::fs::canonicalize(&target_dir).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing target dir '{}': {e}",
                target_dir.display()
            ))
        })?;
        let target_base_name = target_canon
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string);

        // Support standalone movie files placed directly in a root folder (where target_dir is a file).
        if target_canon.is_file() {
            let file_name = target_canon
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string);
            if ensure_within_root(&root_canon, &target_canon).is_ok()
                && is_video_file(&target_canon)
                && let Some(file_name) = file_name
                && !is_anime_extra_filename(&file_name)
                && !is_ignored_video_extra_filename(&file_name)
            {
                let size_bytes = match std::fs::metadata(&target_canon) {
                    Ok(m) => i64::try_from(m.len()).unwrap_or(i64::MAX),
                    Err(err) => {
                        return Ok(DiscoveryOutcome {
                            files: Vec::new(),
                            walk_errors: vec![format!(
                                "Failed reading metadata for '{}': {err}",
                                target_canon.display()
                            )],
                        });
                    }
                };
                return Ok(DiscoveryOutcome {
                    files: vec![DiscoveredVideoFile {
                        abs_path: target_canon,
                        relative_path: file_name.clone(),
                        file_name,
                        parent_dir_name: None,
                        size_bytes,
                    }],
                    walk_errors: Vec::new(),
                });
            }
            return Ok(DiscoveryOutcome {
                files: Vec::new(),
                walk_errors: Vec::new(),
            });
        }

        let mut files = Vec::new();
        let mut walk_errors = Vec::new();
        let recycle_bin_filter = Arc::new(recycle_bin);
        let walker = WalkDir::new(&target_canon)
            .follow_links(false)
            .skip_hidden(false)
            .sort(true)
            .max_depth(MAX_SCAN_DEPTH)
            .process_read_dir(move |_depth, _path, _state, children| {
                children.retain(|child_res| {
                    let Ok(entry) = child_res else {
                        return true;
                    };
                    if entry.file_type().is_symlink() {
                        return false;
                    }
                    if entry.file_type().is_dir() {
                        let name = entry.file_name().to_str().unwrap_or("");
                        if is_ignored_dir_name(name) {
                            return false;
                        }
                        if is_within_recycle_bin(&entry.path(), recycle_bin_filter.as_deref()) {
                            return false;
                        }
                    }
                    true
                });
            });

        for entry_res in walker {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    walk_errors.push(err.to_string());
                    continue;
                }
            };
            if let Some(err) = entry
                .read_children
                .as_ref()
                .and_then(|rc| rc.error())
            {
                walk_errors.push(err.to_string());
                continue;
            }
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if ensure_within_root(&root_canon, &path).is_err() {
                continue;
            }
            if !is_video_file(&path) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_anime_extra_filename(file_name) || is_ignored_video_extra_filename(file_name) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&target_canon) else {
                continue;
            };
            let Ok(relative_path) = normalize_rel_path(rel) else {
                continue;
            };
            let size_bytes = match entry.metadata() {
                Ok(m) => i64::try_from(m.len()).unwrap_or(i64::MAX),
                Err(err) => {
                    walk_errors.push(format!(
                        "Failed reading metadata for '{}': {err}",
                        path.display()
                    ));
                    continue;
                }
            };
            let parent_dir_name = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .map(str::to_string)
                .filter(|name| target_base_name.as_deref() != Some(name.as_str()));

            let file_name_owned = file_name.to_string();
            files.push(DiscoveredVideoFile {
                abs_path: path,
                relative_path,
                file_name: file_name_owned,
                parent_dir_name,
                size_bytes,
            });
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(DiscoveryOutcome { files, walk_errors })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Directory walk task panicked: {e}")))?
}

pub(super) async fn discover_unmatched_files(
    root_folder_id: RootFolderId,
    media_type: MediaType,
    rf_path: PathBuf,
    owned_dirs: HashSet<PathBuf>,
    recycle_bin: Option<PathBuf>,
    max_items: usize,
) -> Result<UnmatchedDiscoveryOutcome, CoreError> {
    tokio::task::spawn_blocking(move || {
        let rf_canon = std::fs::canonicalize(&rf_path).map_err(|e| {
            CoreError::Internal(anyhow::anyhow!(
                "Failed canonicalizing root '{}': {e}",
                rf_path.display()
            ))
        })?;

        let mut out = Vec::new();
        let mut hit_cap = false;
        let mut walk_errors = Vec::new();
        let mut seen_show_folders: HashSet<String> = HashSet::new();
        let recycle_bin_filter = Arc::new(recycle_bin);
        let owned_dirs_arc = Arc::new(owned_dirs);
        let owned_dirs_filter = owned_dirs_arc.clone();
        let walker = WalkDir::new(&rf_canon)
            .follow_links(false)
            .skip_hidden(false)
            .sort(true)
            .max_depth(MAX_SCAN_DEPTH)
            .process_read_dir(move |_depth, _path, _state, children| {
                children.retain(|child_res| {
                    let Ok(entry) = child_res else {
                        return true;
                    };
                    if entry.file_type().is_symlink() {
                        return false;
                    }
                    if entry.file_type().is_dir() {
                        let name = entry.file_name().to_str().unwrap_or("");
                        // At root depth 0, only skip system/NAS/disc dirs so top-level media
                        // folders like `/media/tv/Extras` or `/media/movies/Shorts` remain visible.
                        let ignored = if entry.depth == 1 {
                            is_ignored_system_dir_name(name)
                        } else {
                            is_ignored_dir_name(name)
                        };
                        if ignored {
                            return false;
                        }
                        let entry_path = entry.path();
                        if is_within_recycle_bin(&entry_path, recycle_bin_filter.as_deref()) {
                            return false;
                        }
                        if owned_dirs_filter.contains(&entry_path) {
                            return false;
                        }
                    }
                    true
                });
            });

        for entry_res in walker {
            let entry = match entry_res {
                Ok(e) => e,
                Err(err) => {
                    if walk_errors.len() < MAX_DISCOVERY_WALK_ERRORS {
                        walk_errors.push(err.to_string());
                    }
                    continue;
                }
            };
            if let Some(err) = entry.read_children.as_ref().and_then(|rc| rc.error()) {
                if walk_errors.len() < MAX_DISCOVERY_WALK_ERRORS {
                    walk_errors.push(err.to_string());
                }
                continue;
            }
            if entry.depth() == 0 || !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if owned_dirs_arc.contains(&path) {
                continue;
            }
            if ensure_within_root(&rf_canon, &path).is_err() || !is_video_file(&path) {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_anime_extra_filename(file_name) || is_ignored_video_extra_filename(file_name) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&rf_canon) else {
                continue;
            };
            let Ok(relative_path) = normalize_rel_path(rel) else {
                continue;
            };
            // For Series/Anime libraries, discovery groups strictly by top-level show folder.
            // Once an unowned show folder yields one valid video file, skip its remaining episodes
            // so large multi-thousand-episode libraries never truncate at MAX_UNMATCHED_FILES.
            if media_type != MediaType::Movie
                && let Some((first_segment, _)) = relative_path.split_once('/')
                && !seen_show_folders.insert(first_segment.to_string())
            {
                continue;
            }
            if out.len() >= max_items {
                hit_cap = true;
                break;
            }

            let parsed = parse_release_name(file_name);
            let parsed_episodes = if !parsed.episodes.is_empty() {
                parsed.episodes
            } else {
                parsed.episode.into_iter().collect()
            };
            let size_bytes = entry
                .metadata()
                .map(|m| i64::try_from(m.len()).unwrap_or(i64::MAX))
                .unwrap_or(0);

            out.push(UnmatchedFile {
                root_folder_id,
                relative_path,
                size_bytes,
                parsed_title: parsed.title,
                parsed_year: parsed.year,
                parsed_season: parsed.season,
                parsed_episodes,
            });
        }

        out.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(UnmatchedDiscoveryOutcome {
            files: out,
            hit_cap,
            walk_errors,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(anyhow::anyhow!("Unmatched walk task panicked: {e}")))?
}

pub(super) fn match_episodes_for_file(
    media_type: &str,
    parsed: &ParsedRelease,
    file_name: &str,
    parent_dir_name: Option<&str>,
    episodes: &[episodes::Model],
) -> Vec<EpisodeId> {
    if episodes.is_empty() {
        return Vec::new();
    }

    let folder_season = parent_dir_name.and_then(extract_season_from_folder);
    let season = parsed.season.or(folder_season);

    let ep_nums: Vec<i32> = if !parsed.episodes.is_empty() {
        parsed.episodes.clone()
    } else if let Some(ep) = parsed.episode {
        vec![ep]
    } else if folder_season.is_some() && parsed.air_date.is_none() {
        extract_bare_episode_number(file_name).into_iter().collect()
    } else {
        Vec::new()
    };

    let mut matched_ids = BTreeSet::new();

    // 1. Standard (season, episode) first; fall back to scene (scene_season, scene_episode) per token.
    if let Some(s) = season
        && !ep_nums.is_empty()
    {
        for &ep_num in &ep_nums {
            let mut found_canonical = false;
            for ep in episodes {
                if ep.season_number == s && ep.episode_number == ep_num {
                    matched_ids.insert(ep.id);
                    found_canonical = true;
                }
            }
            if !found_canonical {
                for ep in episodes {
                    if ep.scene_season_number == Some(s) && ep.scene_episode_number == Some(ep_num) {
                        matched_ids.insert(ep.id);
                    }
                }
            }
        }
    }

    // 2. Daily show air-date matching (YYYY-MM-DD).
    if matched_ids.is_empty()
        && let Some(ref air_date) = parsed.air_date
    {
        for ep in episodes {
            if ep.air_date.as_deref() == Some(air_date.as_str()) {
                matched_ids.insert(ep.id);
            }
        }
    }

    // 3. Anime / absolute episode matching (single or bounded range).
    if matched_ids.is_empty()
        && (media_type == "anime" || parsed.season.is_none())
        && let Some(abs_start) = parsed.absolute_episode
    {
        let abs_end = parsed
            .absolute_episode_end
            .filter(|&end| end >= abs_start && end - abs_start <= 50)
            .unwrap_or(abs_start);
        for abs_num in abs_start..=abs_end {
            let mut found_canonical = false;
            for ep in episodes {
                if ep.absolute_number == Some(abs_num) {
                    matched_ids.insert(ep.id);
                    found_canonical = true;
                }
            }
            if !found_canonical {
                for ep in episodes {
                    if ep.scene_absolute_number == Some(abs_num) {
                        matched_ids.insert(ep.id);
                    }
                }
            }
        }
    }

    matched_ids.into_iter().map(EpisodeId::new).collect()
}

pub(super) fn clean_opt_len_str(raw: Option<String>, max_len: usize) -> Option<String> {
    raw.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(max_len).collect())
}

/// Extracts an embedded TMDB numeric ID from folder or file names such as
/// `{tmdb-438631}`, `[tmdbid-438631]`, or `{tmdb=438631}`.
pub(super) fn extract_embedded_tmdb_id(text: &str) -> Option<i32> {
    extract_embedded_numeric_id(
        text,
        &[
            "{tmdb-",
            "[tmdb-",
            "{tmdbid-",
            "[tmdbid-",
            "{tmdb=",
            "[tmdb=",
            "tmdbid-",
        ],
    )
}

/// Extracts an embedded TVDB numeric ID from folder or file names such as
/// `{tvdb-81189}`, `[tvdbid-81189]`, or `{tvdb=81189}`.
pub(super) fn extract_embedded_tvdb_id(text: &str) -> Option<i32> {
    extract_embedded_numeric_id(
        text,
        &[
            "{tvdb-",
            "[tvdb-",
            "{tvdbid-",
            "[tvdbid-",
            "{tvdb=",
            "[tvdb=",
            "tvdbid-",
        ],
    )
}

fn extract_embedded_numeric_id(text: &str, markers: &[&str]) -> Option<i32> {
    let lower = text.to_ascii_lowercase();
    for marker in markers {
        if let Some(pos) = lower.find(marker) {
            let rest = &lower[pos + marker.len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty()
                && let Ok(id) = digits.parse::<i32>()
                && id > 0
            {
                return Some(id);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::group_discovered_candidates;
    use crate::scanner::types::UnmatchedFile;
    use marquee_domain::{MediaType, RootFolderId};

    fn uf(rel: &str, title: &str, year: Option<i32>) -> UnmatchedFile {
        UnmatchedFile {
            root_folder_id: RootFolderId::new(1),
            relative_path: rel.to_string(),
            size_bytes: 1_000_000,
            parsed_title: title.to_string(),
            parsed_year: year,
            parsed_season: None,
            parsed_episodes: Vec::new(),
        }
    }

    #[test]
    fn flat_folder_same_title_different_years_are_not_multi_version_siblings() {
        let found = vec![
            uf("Movies/Gold (2016).mkv", "Gold", Some(2016)),
            uf("Movies/Gold (2022).mkv", "Gold", Some(2022)),
            uf("Dune (2021)/Dune (2021) 1080p.mkv", "Dune", Some(2021)),
            uf("Dune (2021)/Dune (2021) 2160p.mkv", "Dune", Some(2021)),
        ];
        let mut unmatched = Vec::new();
        let candidates =
            group_discovered_candidates(RootFolderId::new(1), MediaType::Movie, found, &mut unmatched);

        let gold_2016 = candidates
            .iter()
            .find(|c| c.folder_rel.contains("Gold (2016)"))
            .unwrap();
        let gold_2022 = candidates
            .iter()
            .find(|c| c.folder_rel.contains("Gold (2022)"))
            .unwrap();
        assert!(!gold_2016.is_multi_version_sibling);
        assert!(!gold_2022.is_multi_version_sibling);

        let dune_1080 = candidates
            .iter()
            .find(|c| c.folder_rel.contains("1080p"))
            .unwrap();
        let dune_2160 = candidates
            .iter()
            .find(|c| c.folder_rel.contains("2160p"))
            .unwrap();
        assert!(dune_1080.is_multi_version_sibling);
        assert!(dune_2160.is_multi_version_sibling);
    }

    #[test]
    fn daily_air_date_takes_precedence_over_bare_number_in_year_season_folder() {
        use super::match_episodes_for_file;
        use marquee_db::entities::episodes;
        use marquee_domain::EpisodeId;
        use marquee_domain::parser::parse_release_name;

        let mk = |id: i64, season: i32, ep: i32, air_date: &str| episodes::Model {
            id,
            media_item_id: 1,
            season_id: season as i64,
            season_number: season,
            episode_number: ep,
            absolute_number: None,
            scene_season_number: None,
            scene_episode_number: None,
            scene_absolute_number: None,
            title: None,
            overview: None,
            air_date: Some(air_date.to_string()),
            air_timestamp: None,
            runtime_mins: None,
        };
        let eps = vec![
            mk(15, 2026, 15, "2026-01-20"),
            mk(42, 2026, 42, "2026-03-15"),
        ];

        let fname = "The Daily Show - 2026-03-15 - Episode 15.mkv";
        let parsed = parse_release_name(fname);
        let matched = match_episodes_for_file("series", &parsed, fname, Some("Season 2026"), &eps);
        assert_eq!(matched, vec![EpisodeId::new(42)]);
    }

    #[test]
    fn multi_part_grouping_splits_sequels_and_groups_genuine_cd_splits() {
        let found = vec![
            // Distinct sequel movies sharing a collection folder must NOT collapse.
            uf("Dune Collection/Dune Part 1 (2021).mkv", "Dune Part 1", Some(2021)),
            uf("Dune Collection/Dune Part 2 (2024).mkv", "Dune Part 2", Some(2024)),
            uf(
                "HP/Harry Potter and the Deathly Hallows Part 1 (2010).mkv",
                "Harry Potter and the Deathly Hallows Part 1",
                Some(2010),
            ),
            uf(
                "HP/Harry Potter and the Deathly Hallows Part 2 (2011).mkv",
                "Harry Potter and the Deathly Hallows Part 2",
                Some(2011),
            ),
            // Genuine CD1/CD2 split of the exact same movie MUST stay grouped.
            uf("LOTR (2001)/Lord of the Rings (2001) - CD1.mkv", "Lord of the Rings CD1", Some(2001)),
            uf("LOTR (2001)/Lord of the Rings (2001) - CD2.mkv", "Lord of the Rings CD2", Some(2001)),
        ];
        let mut unmatched = Vec::new();
        let candidates =
            group_discovered_candidates(RootFolderId::new(1), MediaType::Movie, found, &mut unmatched);

        assert_eq!(candidates.len(), 5);
        assert!(candidates.iter().any(|c| c.folder_rel == "Dune Collection/Dune Part 1 (2021).mkv"));
        assert!(candidates.iter().any(|c| c.folder_rel == "Dune Collection/Dune Part 2 (2024).mkv"));
        assert!(candidates.iter().any(|c| c.folder_rel.contains("Part 1 (2010).mkv")));
        assert!(candidates.iter().any(|c| c.folder_rel.contains("Part 2 (2011).mkv")));

        let lotr = candidates.iter().find(|c| c.folder_rel == "LOTR (2001)").unwrap();
        assert!(!lotr.is_standalone_file);
        assert_eq!(lotr.files.len(), 2);
    }

    #[tokio::test]
    async fn discover_unmatched_short_circuits_series_show_folders_and_filters_extras() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("tv");
        std::fs::create_dir_all(root.join("Show A/Season 01")).unwrap();
        std::fs::write(root.join("Show A/Season 01/Show.A.S01E01.mkv"), b"ep1").unwrap();
        std::fs::write(root.join("Show A/Season 01/Show.A.S01E02.mkv"), b"ep2").unwrap();
        std::fs::write(root.join("Show A/Season 01/Show.A.S01E03.mkv"), b"ep3").unwrap();
        std::fs::write(root.join("Show A/Show.A-trailer.mkv"), b"trailer").unwrap();
        std::fs::create_dir_all(root.join("Show B/Season 01")).unwrap();
        std::fs::write(root.join("Show B/Season 01/Show.B.S01E01.mkv"), b"ep1").unwrap();
        std::fs::write(root.join("Show B/sample.mkv"), b"sample").unwrap();

        let outcome = super::discover_unmatched_files(
            RootFolderId::new(1),
            MediaType::Series,
            root,
            std::collections::HashSet::new(),
            None,
            100,
        )
        .await
        .unwrap();

        assert!(!outcome.hit_cap);
        assert!(outcome.walk_errors.is_empty());
        assert_eq!(
            outcome.files.len(),
            2,
            "expected 1 representative file per unowned show folder, got {:?}",
            outcome.files
        );
    }
}
