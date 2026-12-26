//! Season, episode, multi-episode, daily air-date, and anime batch/range token extractors.
//!
//! Owns `extract_season_from_folder`, `extract_bare_episode_number`, `AnimeEpMatch`, and submodules
//! `standard` (`SxxExx`, `NxNN`, season packs, air dates) and `anime` (fansub numbering & batch ranges).
//! Does *not* own codec/quality metadata (`metadata/`) or title cleanup (`title.rs`).
//! Invariant: caps expanded multi-episode lists at 200 entries and avoids O(N²) delimiter scans.

mod anime;
mod standard;

pub(super) use self::anime::{extract_anime_episode_or_range, parse_ep_or_range_prefix};
pub use self::anime::extract_bare_episode_number;
pub use self::standard::extract_season_from_folder;
pub(super) use self::standard::{
    extract_air_date_with_pos, extract_season_episodes_with_pos, find_season_marker,
};
