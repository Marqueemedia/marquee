//! Collection catalog management (`upsert_collection`, TMDB sync, list/detail queries, updates).
//!
//! Owns submodule wiring for collection sync/writes (`sync`) and read/projection queries (`queries`).
//! Does *not* own movie metadata refresh (`catalog::refresh::movie`) or background scheduling (`catalog::jobs`).
//! Invariant: sync writes acquire `catalog:collection:{tmdb_id}` advisory locks on PostgreSQL.

mod queries;
mod sync;

#[cfg(test)]
mod tests;
