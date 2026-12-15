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
pub use sync::{
    CatalogKind, CatalogProfileEntry, ParsedRawPayload, QualitySyncClient, QualitySyncResult,
    SyncedCustomFormat, SyncedQualityProfile, map_arr_numeric_field, map_trash_implementation,
    slug_from_url, slugify,
};
