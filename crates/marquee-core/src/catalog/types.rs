//! Data transfer views, filter inputs, and monitor-preset evaluation for `CatalogService`.
//!
//! Owns catalog summary/detail DTOs, collection/episode/unmatched view types, upsert inputs,
//! and `evaluate_monitor_preset`. Does *not* own DB queries (`catalog::media_queries`,
//! `catalog::episodes`, `catalog::collections`) or input sanitization (`catalog::validation`).
//! Invariant: pure serializable types and deterministic helpers with zero DB or network I/O.

use chrono::{DateTime, NaiveDate, Utc};
use marquee_domain::{
    AnimeMappingId, CollectionId, EpisodeId, EpisodeOrdering, ExternalIdProvider, GenreId,
    LibraryId, MediaFileId, MediaItemId, MediaType, MinimumAvailability, MonitorPreset, PersonId,
    QualityProfileId, RatingSource, RootFolderId, SeasonId, SeriesType, TagId, VersionTargetId,
};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedItemView {
    pub id: MediaItemId,
    pub title: String,
    pub year: Option<i32>,
    pub media_type: MediaType,
    pub library_id: Option<LibraryId>,
    pub library_name: Option<String>,
    pub folder_path: Option<String>,
    pub sample_file: Option<String>,
    pub file_count: i64,
    pub total_size_bytes: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedFileView {
    pub file_id: MediaFileId,
    pub media_item_id: MediaItemId,
    pub media_title: String,
    pub media_year: Option<i32>,
    pub media_type: MediaType,
    pub tmdb_id: Option<i32>,
    pub library_id: LibraryId,
    pub library_name: String,
    pub version_target_id: VersionTargetId,
    pub version_label: String,
    pub relative_path: String,
    pub size_bytes: i64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnmatchedSummaryView {
    pub unmatched_items: Vec<UnmatchedItemView>,
    pub unmatched_files: Vec<UnmatchedFileView>,
    pub total_count: usize,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct UnmatchedCountView {
    pub unmatched_items_count: usize,
    pub unmatched_files_count: usize,
    pub total_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalIdView {
    pub provider: ExternalIdProvider,
    pub external_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaAliasView {
    pub alias: String,
    pub language: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GenreView {
    pub id: GenreId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaCreditView {
    pub person_id: PersonId,
    pub tmdb_person_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    /// `"cast"` or `"crew"`
    pub credit_type: String,
    pub department: Option<String>,
    pub job: Option<String>,
    pub character_name: Option<String>,
    pub billing_order: i32,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaRatingView {
    pub source: RatingSource,
    pub score: f64,
    pub normalized_score: i32,
    pub votes: Option<i32>,
    pub url: Option<String>,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MovieDetailsView {
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    pub studio: Option<String>,
    pub popularity: Option<f64>,
    pub youtube_trailer_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeriesDetailsView {
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    pub air_time: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaItemSummary {
    pub id: MediaItemId,
    pub media_type: MediaType,
    pub title: String,
    pub original_title: Option<String>,
    pub sort_title: String,
    pub year: Option<i32>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub poster_rev: Option<String>,
    pub backdrop_rev: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub collection_id: Option<CollectionId>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeView {
    pub id: EpisodeId,
    pub season_id: SeasonId,
    pub season_number: i32,
    pub episode_number: i32,
    pub tvdb_id: Option<i64>,
    pub absolute_number: Option<i32>,
    pub scene_season_number: Option<i32>,
    pub scene_episode_number: Option<i32>,
    pub scene_absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SeasonWithEpisodesView {
    pub id: SeasonId,
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub poster_rev: Option<String>,
    pub air_date: Option<String>,
    pub episodes: Vec<EpisodeView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaItemDetail {
    pub id: MediaItemId,
    pub media_type: MediaType,
    pub title: String,
    pub original_title: Option<String>,
    pub sort_title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: String,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub banner_url: Option<String>,
    pub clearlogo_url: Option<String>,
    pub poster_rev: Option<String>,
    pub backdrop_rev: Option<String>,
    pub banner_rev: Option<String>,
    pub clearlogo_rev: Option<String>,
    pub artwork_updated_at: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub tmdb_rating: Option<f64>,
    pub tmdb_votes: Option<i32>,
    pub imdb_rating: Option<f64>,
    pub imdb_votes: Option<i32>,
    pub original_language: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub collection_name: Option<String>,
    pub last_metadata_sync_at: Option<DateTime<Utc>>,
    pub movie_details: Option<MovieDetailsView>,
    pub series_details: Option<SeriesDetailsView>,
    pub external_ids: Vec<ExternalIdView>,
    pub aliases: Vec<MediaAliasView>,
    pub genres: Vec<GenreView>,
    pub ratings: Vec<MediaRatingView>,
    pub credits: Vec<MediaCreditView>,
    pub seasons: Vec<SeasonWithEpisodesView>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct UpsertAliasInput {
    pub alias: String,
    pub language: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone)]
pub struct UpsertMovieInput {
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub in_cinemas_date: Option<String>,
    pub digital_release_date: Option<String>,
    pub physical_release_date: Option<String>,
    pub external_ids: Vec<(ExternalIdProvider, String)>,
    pub aliases: Vec<UpsertAliasInput>,
    pub genres: Vec<String>,
    pub synced_now: bool,
}

#[derive(Debug, Clone)]
pub struct UpsertSeriesInput {
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub status: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub content_rating: Option<String>,
    pub original_language: Option<String>,
    pub series_type: SeriesType,
    pub broadcast_type: Option<String>,
    pub network_name: Option<String>,
    pub episode_ordering: EpisodeOrdering,
    pub tmdb_episode_group_id: Option<String>,
    pub external_ids: Vec<(ExternalIdProvider, String)>,
    pub aliases: Vec<UpsertAliasInput>,
    pub genres: Vec<String>,
    pub synced_now: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateMediaItemInput {
    pub media_type: Option<MediaType>,
    pub title: Option<String>,
    pub year: Option<Option<i32>>,
    pub overview: Option<Option<String>>,
    pub status: Option<Option<String>>,
    pub poster_url: Option<Option<String>>,
    pub backdrop_url: Option<Option<String>>,
    pub runtime_mins: Option<Option<i32>>,
    pub content_rating: Option<Option<String>>,
    pub original_language: Option<Option<String>>,
    pub in_cinemas_date: Option<Option<String>>,
    pub digital_release_date: Option<Option<String>>,
    pub physical_release_date: Option<Option<String>>,
    pub series_type: Option<SeriesType>,
    pub episode_ordering: Option<EpisodeOrdering>,
    pub tmdb_episode_group_id: Option<Option<String>>,
    pub network_name: Option<Option<String>>,
    pub broadcast_type: Option<Option<String>>,
    pub aliases: Option<Vec<UpsertAliasInput>>,
    pub genres: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct UpsertEpisodeInput {
    pub episode_number: i32,
    pub tvdb_id: Option<i64>,
    pub absolute_number: Option<i32>,
    pub scene_season_number: Option<i32>,
    pub scene_episode_number: Option<i32>,
    pub scene_absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct UpsertSeasonInput {
    pub season_number: i32,
    pub name: Option<String>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub air_date: Option<String>,
    pub episodes: Vec<UpsertEpisodeInput>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeSyncSummary {
    pub media_item_id: MediaItemId,
    pub seasons_upserted: usize,
    pub episodes_upserted: usize,
    pub target_episodes_added: usize,
    pub targets_recomputed: usize,
}

#[derive(Debug, Clone, Default)]
pub struct MediaCatalogFilter {
    pub media_type: Option<MediaType>,
    pub search: Option<String>,
    pub year: Option<i32>,
    pub content_rating: Option<String>,
    pub genre: Option<String>,
    pub collection_id: Option<CollectionId>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub library_id: Option<LibraryId>,
    pub tag_id: Option<TagId>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub sort_by: Option<String>,
    pub sort_dir: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct EpisodeListFilter {
    pub media_item_id: Option<MediaItemId>,
    pub version_target_id: Option<VersionTargetId>,
    pub season_number: Option<i32>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub air_date_from: Option<String>,
    pub air_date_to: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeDetailView {
    pub id: EpisodeId,
    pub media_item_id: MediaItemId,
    pub season_id: SeasonId,
    pub season_number: i32,
    pub episode_number: i32,
    pub tvdb_id: Option<i64>,
    pub absolute_number: Option<i32>,
    pub scene_season_number: Option<i32>,
    pub scene_episode_number: Option<i32>,
    pub scene_absolute_number: Option<i32>,
    pub title: Option<String>,
    pub overview: Option<String>,
    pub air_date: Option<String>,
    pub air_timestamp: Option<DateTime<Utc>>,
    pub runtime_mins: Option<i32>,
    pub version_target_id: Option<VersionTargetId>,
    pub monitored: Option<bool>,
    pub has_file: Option<bool>,
    pub cutoff_met: Option<bool>,
    pub media_file_id: Option<MediaFileId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionPartView {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub has_file: bool,
    pub excluded: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionSummary {
    pub id: CollectionId,
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub poster_rev: Option<String>,
    pub backdrop_rev: Option<String>,
    pub artwork_updated_at: Option<DateTime<Utc>>,
    pub monitored: bool,
    pub library_id: Option<LibraryId>,
    pub root_folder_id: Option<RootFolderId>,
    pub quality_profile_id: Option<QualityProfileId>,
    pub minimum_availability: MinimumAvailability,
    pub search_on_add: bool,
    pub part_count: usize,
    pub available_count: usize,
    pub owned_count: usize,
    pub missing_count: usize,
    pub parts: Vec<CollectionPartView>,
    pub last_synced_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionDetail {
    pub summary: CollectionSummary,
    pub parts: Vec<CollectionPartView>,
}

#[derive(Debug, Clone)]
pub struct UpsertCollectionPartInput {
    pub tmdb_movie_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub release_date: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpsertCollectionInput {
    pub tmdb_id: i32,
    pub title: String,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub parts: Vec<UpsertCollectionPartInput>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCollectionInput {
    pub monitored: Option<bool>,
    pub library_id: Option<Option<LibraryId>>,
    pub root_folder_id: Option<Option<RootFolderId>>,
    pub quality_profile_id: Option<Option<QualityProfileId>>,
    pub minimum_availability: Option<MinimumAvailability>,
    pub search_on_add: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct AnimeMappingQuery {
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnimeMappingView {
    pub id: AnimeMappingId,
    pub anilist_id: Option<i32>,
    pub anidb_id: Option<i32>,
    pub mal_id: Option<i32>,
    pub tmdb_id: Option<i32>,
    pub tvdb_id: Option<i32>,
    pub imdb_id: Option<String>,
    pub media_type: String,
    pub season_tmdb: Option<i32>,
    pub season_tvdb: Option<i32>,
    pub source: String,
    pub updated_at: DateTime<Utc>,
}

/// Evaluate whether an episode should be monitored under `preset`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_monitor_preset(
    preset: MonitorPreset,
    season_number: i32,
    episode_number: i32,
    air_date: Option<&str>,
    air_timestamp: Option<DateTime<Utc>>,
    has_file: bool,
    latest_season: Option<i32>,
    now: DateTime<Utc>,
) -> bool {
    match preset {
        MonitorPreset::None => false,
        MonitorPreset::All => season_number > 0,
        MonitorPreset::Future => {
            if season_number <= 0 {
                return false;
            }
            if let Some(ts) = air_timestamp {
                return ts > now;
            }
            if let Some(date_str) = air_date.map(str::trim).filter(|s| !s.is_empty()) {
                return NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
                    .is_ok_and(|d| d >= now.date_naive());
            }
            true
        }
        MonitorPreset::Missing => season_number > 0 && !has_file,
        MonitorPreset::Existing => season_number > 0 && has_file,
        MonitorPreset::FirstSeason => season_number == 1,
        MonitorPreset::LatestSeason => latest_season.is_some_and(|s| s > 0 && season_number == s),
        MonitorPreset::Pilot => season_number == 1 && episode_number == 1,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn evaluate_monitor_preset_covers_all_presets_and_specials() {
        let now = Utc.with_ymd_and_hms(2026, 6, 15, 12, 0, 0).unwrap();

        assert!(!evaluate_monitor_preset(
            MonitorPreset::None,
            1,
            1,
            Some("2026-06-20"),
            None,
            false,
            Some(2),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::All,
            0,
            1,
            Some("2026-06-20"),
            None,
            false,
            Some(2),
            now,
        ));
        assert!(evaluate_monitor_preset(
            MonitorPreset::All,
            1,
            1,
            Some("2026-06-10"),
            None,
            false,
            Some(2),
            now,
        ));

        // Future: same-day air_date counts as upcoming; past does not; TBA (None) counts as future
        assert!(evaluate_monitor_preset(
            MonitorPreset::Future,
            1,
            1,
            Some("2026-06-15"),
            None,
            false,
            Some(1),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::Future,
            1,
            1,
            Some("2026-06-14"),
            None,
            false,
            Some(1),
            now,
        ));
        assert!(evaluate_monitor_preset(
            MonitorPreset::Future,
            1,
            1,
            None,
            None,
            false,
            Some(1),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::Future,
            1,
            1,
            Some("2026-06-20"),
            Some(Utc.with_ymd_and_hms(2026, 6, 15, 11, 59, 0).unwrap()),
            false,
            Some(1),
            now,
        ));

        // Missing & Existing
        assert!(evaluate_monitor_preset(
            MonitorPreset::Missing,
            1,
            2,
            None,
            None,
            false,
            Some(2),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::Missing,
            1,
            2,
            None,
            None,
            true,
            Some(2),
            now,
        ));
        assert!(evaluate_monitor_preset(
            MonitorPreset::Existing,
            1,
            2,
            None,
            None,
            true,
            Some(2),
            now,
        ));

        // FirstSeason, LatestSeason, Pilot
        assert!(evaluate_monitor_preset(
            MonitorPreset::FirstSeason,
            1,
            3,
            None,
            None,
            false,
            Some(2),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::FirstSeason,
            2,
            1,
            None,
            None,
            false,
            Some(2),
            now,
        ));
        assert!(evaluate_monitor_preset(
            MonitorPreset::LatestSeason,
            2,
            1,
            None,
            None,
            false,
            Some(2),
            now,
        ));
        assert!(evaluate_monitor_preset(
            MonitorPreset::Pilot,
            1,
            1,
            None,
            None,
            false,
            Some(2),
            now,
        ));
        assert!(!evaluate_monitor_preset(
            MonitorPreset::Pilot,
            1,
            2,
            None,
            None,
            false,
            Some(2),
            now,
        ));
    }
}
