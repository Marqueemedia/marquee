//! Filesystem video discovery, candidate grouping, and episode-to-file matching for `scanner`.
//!
//! Owns the module facade re-exporting directory walks (`discovery::walk`), candidate grouping
//! (`discovery::grouping`), episode matching (`discovery::episode_match`), and embedded ID helpers.
//! Does *not* own DB indexing (`scanner::scan_indexing`) or TMDB lookups (`scanner::tmdb_match`).
//! Invariants: walks run on `spawn_blocking`, enforce root confinement, cap walk errors, and honor
//! `CancellationToken`.

mod episode_match;
mod grouping;
#[cfg(test)]
mod tests;
mod walk;

pub(super) use self::episode_match::{extract_movie_part_number, match_episodes_for_file};
pub(super) use self::grouping::{format_resolution_label, group_discovered_candidates};
pub(super) use self::walk::{discover_unmatched_files, discover_video_files_in_dir};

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
