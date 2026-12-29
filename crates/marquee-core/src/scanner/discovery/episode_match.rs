//! Filename-to-episode matching and multi-part movie token extraction for scanner discovery.
//!
//! Owns `extract_movie_part_number` and `match_episodes_for_file`. Does *not* own filesystem
//! traversal (`discovery::walk`) or candidate grouping (`discovery::grouping`).
//! Invariants: prefers canonical `(season, episode)` over scene numbering, gives daily air dates
//! precedence over bare episode numbers in year-named season folders, and bounds absolute ranges.

use std::collections::BTreeSet;

use marquee_db::entities::episodes;
use marquee_domain::EpisodeId;
use marquee_domain::parser::{
    ParsedRelease, extract_bare_episode_number, extract_season_from_folder,
};

pub(in crate::scanner) fn extract_movie_part_number(file_name: &str) -> Option<u32> {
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

pub(in crate::scanner) fn match_episodes_for_file(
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
                    if ep.scene_season_number == Some(s) && ep.scene_episode_number == Some(ep_num)
                    {
                        matched_ids.insert(ep.id);
                    }
                }
            }
        }
    }

    if matched_ids.is_empty()
        && let Some(ref air_date) = parsed.air_date
    {
        for ep in episodes {
            if ep.air_date.as_deref() == Some(air_date.as_str()) {
                matched_ids.insert(ep.id);
            }
        }
    }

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
