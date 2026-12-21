pub mod anime;
pub mod imdb;
pub mod mdblist;
pub mod tmdb;
pub mod tvmaze;
pub mod tvdb;

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use marquee_domain::MediaType;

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
pub use tvdb::{
    DEFAULT_TVDB_BASE_URL, TvdbClient, TvdbEpisode, TvdbSeriesExtended, TvdbTestOutcome,
};
pub use tvmaze::{
    DEFAULT_TVMAZE_BASE_URL, TvMazeClient, TvMazeEpisodeAir, TvMazeShowMeta,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetadataSearchResult {
    pub external_id: String,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
}

#[async_trait]
pub trait MetadataProvider: Send + Sync {
    async fn search(
        &self,
        query: &str,
        media_type: Option<MediaType>,
    ) -> Result<Vec<MetadataSearchResult>>;
}

fn metadata_provider_rps(provider_label: &str) -> u32 {
    match provider_label {
        "tmdb" => 25,
        "tvdb" => 15,
        "tvmaze" => 5,
        "anilist" => 3,
        "thexem" => 5,
        "fribb" => 5,
        "mdblist" => 1,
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
