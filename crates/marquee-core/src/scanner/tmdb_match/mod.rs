//! TMDB/TVDB title normalization, query variant generation, and search-hit scoring for scanner discovery.
//!
//! Owns the module facade re-exporting normalization (`tmdb_match::normalize`), scoring
//! (`tmdb_match::scoring`), and cancellable provider search (`tmdb_match::search`).
//! Does *not* perform DB mutations or filesystem I/O (`scanner::library_scan`, `scanner::scan_indexing`).
//! Invariant: pure deterministic matching logic with zero external mutable state.

mod normalize;
mod scoring;
mod search;
#[cfg(test)]
mod tests;

pub(super) use self::normalize::normalize_match_title;
pub(super) use self::search::{search_tmdb_id, search_tvdb_id};
