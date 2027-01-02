//! External quality-guide sync, bad-groups feeds, and SeaDex anime release recommendation clients.
//!
//! Owns module wiring and re-exports for `bad_groups`, `seadex`, and `sync` (TRaSH Guides /
//! Profilarr / Dictionarry). Does *not* own quality scoring (`marquee-domain::quality`) or
//! persisting synced profiles/formats (`marquee-core::quality`).
//! Invariant: all external guide fetches live here—never raw `reqwest` calls in `marquee-core`.

pub mod bad_groups;
pub mod seadex;
pub mod sync;

pub use bad_groups::{
    BadGroupsFeedOverrides, BadGroupsFetchResult, DICTIONARRY_BANNED_GROUPS_URL,
    TRASH_BAD_DUAL_URL, TRASH_LQ_URL, extract_groups_from_custom_body,
    extract_groups_from_dictionarry_yaml, extract_groups_from_trash_json, fetch_bad_groups_feed,
    fetch_bad_groups_feed_with_resilience,
};
pub use seadex::{
    DEFAULT_SEADEX_BASE_URL, SeaDexClient, SeaDexEntry, SeaDexRelease, match_release_to_seadex,
};
pub(crate) use sync::{ArrCfSpecInput, convert_arr_cf_specs};
pub use sync::{
    CatalogKind, CatalogProfileEntry, ParsedRawPayload, QualitySyncClient, QualitySyncResult,
    SyncedCustomFormat, SyncedQualityProfile, map_arr_numeric_field, map_trash_implementation,
    slug_from_url, slugify,
};
