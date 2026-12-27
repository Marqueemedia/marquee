//! Series and anime metadata refresh, season/episode reconciliation, and ordering updates.
//!
//! Owns submodule wiring for `persist`, `tmdb`, and `tvdb` refresh paths plus anime detection.
//! Does *not* own movie refresh (`refresh::movie`) or enrichment/rating fetching (`refresh::enrich`).
//! Invariant: all remote season/episode/anime correlation fetches complete outside DB write TXs.

mod persist;
mod tmdb;
mod tvdb;

use std::sync::Arc;

use chrono::{DateTime, FixedOffset, Utc};
use marquee_domain::{EpisodeOrdering, ExternalIdProvider, MediaItemId, MediaType, SeriesType};

use crate::catalog::refresh::RefreshedMediaFields;
use crate::catalog::types::{MediaItemDetail, UpsertSeasonInput};

pub(super) fn is_anime_like_series(
    existing: &MediaItemDetail,
    original_language: Option<&str>,
    has_anime_mappings: bool,
) -> bool {
    existing.media_type == MediaType::Anime
        || existing
            .series_details
            .as_ref()
            .is_some_and(|sd| sd.series_type == SeriesType::Anime)
        || original_language
            .is_some_and(|l| l.eq_ignore_ascii_case("ja") || l.eq_ignore_ascii_case("jpn"))
        || has_anime_mappings
}

pub(super) struct SeriesRefreshPersistInput {
    pub(super) id: MediaItemId,
    pub(super) existing_media_type: MediaType,
    pub(super) rematch_merge_keys: Vec<(ExternalIdProvider, i32)>,
    pub(super) fields: RefreshedMediaFields,
    pub(super) ext_ids: Vec<(ExternalIdProvider, String)>,
    pub(super) aliases: Vec<(String, String, Option<String>, String)>,
    pub(super) genres: Vec<String>,
    pub(super) credits: Vec<marquee_integrations::metadata::TmdbCreditPerson>,
    pub(super) seasons_input: Vec<UpsertSeasonInput>,
    pub(super) xem_mappings: Vec<marquee_integrations::metadata::XemEpisodeMapping>,
    pub(super) cour_contexts: Vec<marquee_integrations::metadata::AnimeCourContext>,
    pub(super) cleaned_network: Option<String>,
    pub(super) air_time: Option<String>,
    pub(super) tvmaze_broadcast_type: Option<String>,
    pub(super) auto_daily: bool,
    pub(super) always_upsert_series_details: bool,
    pub(super) rematch_ordering: EpisodeOrdering,
    pub(super) correlation_ordering: EpisodeOrdering,
    pub(super) is_rematch: bool,
    pub(super) merge_if_exists: bool,
    pub(super) full_sync_succeeded: bool,
    pub(super) rescore_files: bool,
    pub(super) preloaded_ruleset: Option<Arc<marquee_domain::quality::CompiledRuleset>>,
    pub(super) now_utc: DateTime<Utc>,
    pub(super) now: DateTime<FixedOffset>,
}

