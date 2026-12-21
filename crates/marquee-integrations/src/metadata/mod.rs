//! External metadata provider clients and shared rate-limited HTTP resilience helper.

pub mod anime;
pub mod imdb;
pub mod mdblist;
pub mod tmdb;
pub mod trakt;
pub mod tvmaze;
pub mod tvdb;

use anyhow::Result;

/// Outcome of a conditional (`If-None-Match`) metadata fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalFetch<T> {
    /// Upstream returned `304 Not Modified`; local cached metadata is still fresh.
    NotModified,
    /// Upstream returned `200 OK` with fresh data and an optional `ETag` header for future revalidation.
    Modified { value: T, etag: Option<String> },
}

pub(crate) use crate::http::deserialize_null_default;
use crate::resilience::{GatedRetryError, HttpResilience};

pub use anime::{
    AniListMediaInfo, AniListNextAiring, AniListRelation, AnimeClient, AnimeCourAiring,
    AnimeCourContext, CorrelatedEpisodeUpdate, DEFAULT_ANILIST_URL, DEFAULT_FRIBB_URL,
    DEFAULT_XEM_BASE_URL, FribbEntry, FribbIndex, FribbSyncResult, ShowEpisodeContext,
    ShowEpisodeKey, XemEpisodeMapping, collect_unique_aliases, correlate_anime_episodes,
    correlate_anime_episodes_detailed, normalize_episode_ordering,
};
pub use imdb::{
    DEFAULT_IMDB_RATINGS_URL, ImdbRatingsClient, ImdbRatingsSyncResult, parse_ratings_tsv_gz,
};
pub use mdblist::{
    DEFAULT_MDBLIST_BASE_URL, MdbListApiError, MdbListApiErrorKind, MdbListClient, MdbListItem,
    MdbListItemsPage, MdbListMediaInfo, MdbListNormalizedRating, MdbListSummary, MdbListTarget,
    MdbListTestOutcome, MdbListUserInfo, parse_mdblist_target,
};
pub use tmdb::{
    DEFAULT_TMDB_BASE_URL, DEFAULT_TMDB_LANGUAGE, DEFAULT_TMDB_REGION, TMDB_BACKDROP_BASE,
    TMDB_IMAGE_BASE, TMDB_PROFILE_BASE, TmdbClient, TmdbCollectionDetails, TmdbCollectionPart,
    TmdbCreditPerson, TmdbDiscoverEntry, TmdbEpisodeGroupDetails, TmdbEpisodeGroupSeason,
    TmdbEpisodeGroupSummary, TmdbEpisodeSummary, TmdbMovieDetails, TmdbMultiSearchResult,
    TmdbPersonCreditEntry, TmdbPersonDetails, TmdbPersonSearchResult, TmdbPreferences,
    TmdbSearchResult, TmdbSeasonSummary, TmdbTestOutcome, TmdbTvDetails, episode_group_type_label,
};
pub use trakt::{
    DEFAULT_TRAKT_BASE_URL, ParsedTraktListTarget, TraktApiError, TraktApiErrorKind,
    TraktChartType, TraktClient, TraktDeviceCode, TraktDevicePollResult, TraktItem, TraktItemsPage,
    TraktLastActivities, TraktListSummary, TraktMediaKind, TraktOAuthToken, TraktPeriod,
    TraktQueryFilters, TraktTestOutcome, TraktUserFeed, TraktUserProfile, parse_trakt_list_url,
    validate_trakt_slug_segment,
};
pub use tvdb::{
    DEFAULT_TVDB_BASE_URL, TVDB_ARTWORK_BASE, TvdbClient, TvdbEpisode, TvdbPreferences,
    TvdbSearchResult, TvdbSeasonSummary, TvdbSeriesExtended, TvdbTestOutcome, TvdbUpdateRecord,
    bcp47_to_tvdb_lang, iso2_to_tvdb_country,
};
pub use tvmaze::{
    DEFAULT_TVMAZE_BASE_URL, TvMazeClient, TvMazeEpisodeAir, TvMazeShowMeta,
};

fn metadata_provider_rps(provider_label: &str) -> u32 {
    match provider_label {
        "tmdb" => 25,
        "tvdb" => 15,
        "tvmaze" => 5,
        "anilist" => 3,
        "thexem" => 5,
        "fribb" => 5,
        "mdblist" => 1,
        "trakt" => 2,
        _ => 10,
    }
}

/// Send a metadata HTTP request through the instance-owned [`HttpResilience`] retry policy
/// with proactive per-provider token-bucket pacing.
pub(crate) async fn send_with_resilience<F>(
    resilience: &HttpResilience,
    provider_label: &str,
    make_req: F,
) -> Result<reqwest::Response>
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let rps = metadata_provider_rps(provider_label);
    let rate_key = format!("metadata:{provider_label}");
    match resilience
        .send_with_retry_gated(
            provider_label,
            || async {
                resilience.acquire_rate_limit(&rate_key, rps).await;
                Ok::<(), std::convert::Infallible>(())
            },
            make_req,
        )
        .await
    {
        Ok(res) => Ok(res),
        Err(GatedRetryError::Http(err)) => Err(err),
        Err(GatedRetryError::Gate(infallible)) => match infallible {},
    }
}
