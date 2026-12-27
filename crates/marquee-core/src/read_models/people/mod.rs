//! Strictly read-only (`ReadDb`) people search, local library cast/crew listings, and person detail views.
//!
//! Owns submodule wiring for `search` and `detail` plus shared constants. Does *not* own syncing
//! `people` / `media_item_credits` rows (`catalog`).
//! Invariants: zero DB writes; remote TMDB person lookups use instance-owned Moka caches keyed by
//! metadata mode/base URL hash and redact URLs in error logs.

mod detail;
mod search;
#[cfg(test)]
mod tests;

pub(super) const LOCAL_PERSON_SEARCH_LIMIT: u64 = 20;
pub(super) const MAX_LIBRARY_PEOPLE_LIMIT: u64 = 100;
pub(super) const MAX_PERSON_SEARCH_CHARS: usize = 256;
