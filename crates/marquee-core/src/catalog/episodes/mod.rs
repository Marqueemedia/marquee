//! Season/episode synchronization, anime correlation persistence, queries, and file-episode links.
//!
//! Owns submodule wiring for `sync`, `anime_correlation`, `file_links`, and read `queries`.
//! Does *not* own remote TMDB/TVDB/AniList fetching (`catalog::refresh`).
//! Invariant: episode writes acquire `catalog:media:{id}` PG advisory locks and protect active downloads.

mod anime_correlation;
mod file_links;
mod queries;
mod sync;

#[cfg(test)]
mod tests;

pub(super) use anime_correlation::apply_anime_episode_correlation_in_tx;
pub(super) use sync::{
    SeriesEpisodesLock, sync_deferred_season_artwork, sync_seasons_and_episodes_unlocked_tx,
};
