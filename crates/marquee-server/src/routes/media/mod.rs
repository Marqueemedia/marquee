//! Media catalog route composition and shared query/input validation helpers.
//!
//! Merges `artwork`, `catalog`, `lookup`, `people`, `targets`, `collections`, and `unmatched`
//! OpenAPI routers and centralizes bounded string, URL, vector, and positive-ID validators for media DTOs.

use std::sync::Arc;

use serde::{Deserialize, Deserializer};
use utoipa_axum::router::OpenApiRouter;

use crate::error::ApiError;
use crate::middleware::ServerState;

mod artwork;
mod catalog;
mod collections;
mod lookup;
mod people;
mod targets;
mod unmatched;

pub use catalog::{
    EpisodeResponse, EpisodeSyncResponse, ExternalIdDto, GenreResponse, ListMediaQuery,
    MediaAliasDto, MediaCreditResponse, MediaItemDetailResponse, MediaItemSummaryResponse,
    MovieDetailsResponse, SeasonWithEpisodesResponse, SeriesDetailsResponse, SyncEpisodesBody,
    UpdateMediaItemBody, UpsertEpisodeBody, UpsertMovieBody, UpsertSeasonBody, UpsertSeriesBody,
};
pub use collections::{
    CollectionDetailResponse, CollectionPartResponse, CollectionSummaryResponse,
    UpdateCollectionBody, UpsertCollectionBody, UpsertCollectionPartBody,
};
pub use lookup::{
    AnimeMappingQueryParams, AnimeMappingResponse, MediaLookupParams, MediaLookupResult,
};
pub use people::{
    LibraryPeopleParams, LocalPersonSummaryResponse, PersonCreditItemResponse,
    PersonDetailResponse, PersonSearchParams, PersonSearchResultResponse,
};
pub use targets::{
    ApplyMonitorPresetBody, BulkEditTargetsBody, CreateTargetBody, DeleteTargetQuery,
    ListTargetsQuery, MediaFileResponse, MoveTargetBody, SetEpisodesMonitoringBody,
    SetSeasonMonitoringBody, TargetEpisodeResponse, UpdateTargetBody, VersionTargetDetailResponse,
    VersionTargetSummaryResponse,
};
pub use unmatched::{
    AssignFileEpisodesBody, RematchMediaBody, UnmatchedCountResponse, UnmatchedFileResponse,
    UnmatchedItemResponse, UnmatchedQuery, UnmatchedSummaryResponse,
};

pub(super) const MAX_TAG_IDS: usize = 128;
pub(super) const MAX_EPISODE_IDS: usize = 500;
pub(super) const MAX_TARGET_IDS: usize = 500;
pub(super) const MAX_OVERVIEW_CHARS: usize = 16_384;
pub(super) const MAX_IMAGE_URL_CHARS: usize = 2048;
pub(super) const MAX_QUERY_TEXT_CHARS: usize = 256;

pub(super) fn deserialize_double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

pub(super) fn default_true() -> bool {
    true
}

pub(super) fn validate_vec_bound(field: &str, len: usize, max: usize) -> Result<(), ApiError> {
    if len > max {
        return Err(ApiError::validation(
            field,
            format!("{field} must contain at most {max} entries"),
        ));
    }
    Ok(())
}

pub(super) fn validate_image_url_opt(field: &str, raw: Option<&str>) -> Result<(), ApiError> {
    let Some(value) = raw else {
        return Ok(());
    };
    if value.chars().any(char::is_control) {
        return Err(ApiError::validation(
            field,
            format!("{field} must not contain control characters"),
        ));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.chars().count() > MAX_IMAGE_URL_CHARS {
        return Err(ApiError::validation(
            field,
            format!("{field} must be {MAX_IMAGE_URL_CHARS} characters or fewer"),
        ));
    }
    if trimmed.starts_with('/') {
        if trimmed.starts_with("//") {
            return Err(ApiError::validation(
                field,
                format!("{field} must not use a protocol-relative URL"),
            ));
        }
        return Ok(());
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        ApiError::validation(
            field,
            format!("{field} must be an http://, https://, or relative '/' URL"),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::validation(
            field,
            format!("{field} must use http://, https://, or a relative '/' path"),
        ));
    }
    Ok(())
}

pub(super) fn validate_overview_opt(field: &str, raw: Option<&str>) -> Result<(), ApiError> {
    if let Some(text) = raw
        && text.chars().count() > MAX_OVERVIEW_CHARS
    {
        return Err(ApiError::validation(
            field,
            format!("{field} must be {MAX_OVERVIEW_CHARS} characters or fewer"),
        ));
    }
    Ok(())
}

pub(super) fn validate_query_text_opt(
    field: &str,
    raw: Option<&str>,
    max_chars: usize,
) -> Result<(), ApiError> {
    if let Some(text) = raw {
        if text.chars().any(char::is_control) {
            return Err(ApiError::validation(
                field,
                format!("{field} must not contain control characters"),
            ));
        }
        if text.chars().count() > max_chars {
            return Err(ApiError::validation(
                field,
                format!("{field} must be {max_chars} characters or fewer"),
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_positive_id_opt(field: &str, val: Option<i32>) -> Result<(), ApiError> {
    if let Some(v) = val
        && v <= 0
    {
        return Err(ApiError::validation(
            field,
            format!("{field} must be a positive integer"),
        ));
    }
    Ok(())
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .merge(artwork::router())
        .merge(catalog::router())
        .merge(lookup::router())
        .merge(people::router())
        .merge(targets::router())
        .merge(collections::router())
        .merge(unmatched::router())
}
