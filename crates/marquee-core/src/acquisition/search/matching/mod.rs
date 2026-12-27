//! Release-to-episode matching, upgrade evaluation, and catalog correlation index.
//!
//! Splits episode/upgrade scoring (`upgrade`) from catalog/title/external-ID/blocklist lookups
//! (`catalog_index`). Does *not* query indexers (`query_and_rank`) or mutate DB state (`grab/`).
//! Invariants: strict scene-first episode precedence and symmetric on-disk scoring (stripping
//! transient `indexer_flags` while preserving `release_year` and SeaDex bonuses).

mod catalog_index;
mod upgrade;

pub(crate) use self::catalog_index::CatalogMatchIndex;
pub(in crate::acquisition::search) use self::catalog_index::{
    BlocklistLookup, ItemExternalIds, load_effective_quality_profiles,
    release_external_id_matches, release_matches_item_constraints,
    release_title_and_year_matches_item,
};
pub(crate) use self::upgrade::{
    UpgradeTargetContext, is_candidate_upgrade_over_target, match_release_to_item_episodes,
};
pub(in crate::acquisition::search) use self::upgrade::{
    candidate_eval_for_upgrade, evaluate_upgrade_over_target, looks_like_tv_release,
    normalize_candidate_size_bytes, resolve_episodes_runtime_mins,
};
