//! External metadata provider clients and shared rate-limited HTTP resilience helper.

pub mod anime;
pub mod imdb;
pub mod mdblist;
pub mod tmdb;
pub mod trakt;
pub mod tvdb;
pub mod tvmaze;

use anyhow::{Context, Result, bail};
use reqwest::header::HeaderMap;

/// Outcome of a conditional (`If-None-Match`) metadata fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalFetch<T> {
    /// Upstream returned `304 Not Modified`; local cached metadata is still fresh.
    NotModified,
    /// Upstream returned `200 OK` with fresh data and an optional `ETag` header for future revalidation.
    Modified { value: T, etag: Option<String> },
}

pub(crate) use crate::http::deserialize_null_default;
use crate::http::{same_url_origin, validate_base_url};
use crate::resilience::{GatedRetryError, HttpResilience};

/// Strips an optional case-insensitive `"Bearer "` prefix from a token/API-key string.
pub(crate) fn strip_bearer_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() > 7 && bytes[..7].eq_ignore_ascii_case(b"bearer ") {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

/// Validates an HTTP `ETag` header value for safe outbound `If-None-Match` use and
/// `http_metadata_cache` `VARCHAR(255)` storage (non-empty, `<= 255` bytes, printable ASCII/space).
pub(crate) fn sanitize_etag_value(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 255
        && trimmed.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    .then_some(trimmed)
}

/// Extracts a validated, trimmed `ETag` header value from an HTTP response.
pub(crate) fn extract_etag_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_etag_value)
        .map(str::to_string)
}

/// Validates a keyless metadata relay base URL, rejecting embedded credentials and official
/// upstream origins that require an API key.
pub(crate) fn validate_relay_base_url(
    raw: &str,
    provider_label: &str,
    official_host: &str,
    default_base_url: &str,
) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{provider_label} relay base URL is required for keyless relay mode");
    }
    let clean_base = validate_base_url(trimmed, trimmed)?;
    let parsed = url::Url::parse(&clean_base)
        .with_context(|| format!("Invalid {provider_label} relay base URL"))?;
    let host_is_official = parsed
        .host_str()
        .is_some_and(|h| h.trim_end_matches('.').eq_ignore_ascii_case(official_host));
    if host_is_official || same_url_origin(&clean_base, default_base_url) {
        bail!("Keyless relay mode cannot target {official_host} directly; provide an API key");
    }
    Ok(clean_base)
}

/// Canonicalizes a metadata search query (trimmed, single-space collapsed, lowercased)
/// for deterministic edge/relay cache reuse.
pub(crate) fn normalize_search_query(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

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
    MdbListItemsPage, MdbListSummary, MdbListTarget, MdbListTestOutcome, MdbListUserInfo,
    parse_mdblist_target,
};
pub use tmdb::{
    DEFAULT_TMDB_BASE_URL, DEFAULT_TMDB_LANGUAGE, DEFAULT_TMDB_REGION, DEFAULT_TMDB_V4_BASE_URL,
    TMDB_BACKDROP_BASE, TMDB_IMAGE_BASE, TMDB_PROFILE_BASE, TmdbClient, TmdbCollectionDetails,
    TmdbCollectionPart, TmdbCreditPerson, TmdbDiscoverEntry, TmdbDiscoverPage,
    TmdbEpisodeGroupDetails, TmdbEpisodeGroupSeason, TmdbEpisodeGroupSummary, TmdbEpisodeSummary,
    TmdbMovieDetails, TmdbMultiSearchResult, TmdbPersonCreditEntry, TmdbPersonDetails,
    TmdbPersonSearchResult, TmdbPreferences, TmdbSearchResult, TmdbSeasonSummary, TmdbTestOutcome,
    TmdbTvDetails, TmdbV4ListSummary, TmdbV4UserClient, episode_group_type_label,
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
pub use tvmaze::{DEFAULT_TVMAZE_BASE_URL, TvMazeClient, TvMazeEpisodeAir, TvMazeShowMeta};

fn metadata_provider_rps(provider_label: &str) -> u32 {
    match provider_label {
        "tmdb" => 25,
        "tmdb_relay" => 6,
        "tvdb" => 15,
        "tvdb_relay" => 6,
        "tvmaze" => 2,
        "anilist" => 1,
        "thexem" => 5,
        "fribb" => 5,
        "mdblist" => 1,
        "trakt" => 2,
        "simkl" => 3,
        "myanimelist" => 2,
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

/// Variant of [`send_with_resilience`] for read-only/idempotent `POST` endpoints (e.g. GraphQL
/// queries and stateless TVDB login).
pub(crate) async fn send_idempotent_post_with_resilience<F>(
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
        .send_with_retry_gated_idempotent(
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
