//! Shared validation, conflict detection, lock-key normalization, and bulk helpers for requests.
//!
//! Owns `create` (`create_request`), `moderation` (`approve`, `decline`, `cancel`, `retry`),
//! `queries` (`list`, `get`, `summary`), and shared helpers (`request_target_media_scope`,
//! `request_target_lock_key`, `ensure_no_conflict_or_already_available_tx`).
//! Does *not* own fulfillment target provisioning (`requests::fulfill`) or reconciliation (`requests::reconcile`).
//! Invariants: `series` and `anime` share the `"tv"` lock/duplicate namespace via `ExternalIdProvider::TmdbTv`.

mod create;
mod moderation;
mod queries;

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, FixedOffset};
use marquee_db::entities::{
    episodes, libraries, media_external_ids, media_request_seasons, media_requests,
    quality_profiles, version_target_episodes, version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaType, QualityProfileId, RequestStatus};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};

use super::policy::profile_matches_media_type;
use crate::error::CoreError;

pub(super) const MAX_NOTE_CHARS: usize = 500;
pub(super) const MAX_DECLINE_REASON_CHARS: usize = 500;
pub(super) const MAX_TITLE_CHARS: usize = 512;
pub(super) const MAX_IMDB_CHARS: usize = 32;
pub(super) const MAX_SEASON_NUMBER: i32 = 2000;
pub(super) const MIN_MEDIA_YEAR: i32 = 1870;
pub(super) const MAX_MEDIA_YEAR: i32 = 2100;
pub(super) const SQL_IN_CHUNK_SIZE: usize = 500;

/// Normalizes `(movie)` vs `(series | anime)` so both TV variants share the same TMDB TV
/// duplicate-detection and advisory-lock namespace.
pub(super) fn request_target_media_scope(
    media_type: MediaType,
) -> (&'static str, &'static [&'static str]) {
    match media_type {
        MediaType::Movie => ("movie", &["movie"]),
        MediaType::Series | MediaType::Anime => ("tv", &["series", "anime"]),
    }
}

/// Canonical PG advisory-lock key for a `(media_type scope, tmdb_id)` request target.
pub(super) fn request_target_lock_key(media_type: MediaType, tmdb_id: i32) -> String {
    let (scope, _) = request_target_media_scope(media_type);
    format!("marquee:req:target:{scope}:{tmdb_id}")
}

pub(super) fn clean_opt_single_line(
    raw: Option<&str>,
    max_chars: usize,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.chars().any(char::is_control) {
        return Err(CoreError::validation(
            format!("{field} cannot contain control characters"),
            Some(field),
        ));
    }
    Ok(Some(s.chars().take(max_chars).collect()))
}

pub(super) fn clean_opt_multiline(
    raw: Option<&str>,
    max_chars: usize,
    field: &'static str,
) -> Result<Option<String>, CoreError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(CoreError::validation(
            format!("{field} cannot contain control characters"),
            Some(field),
        ));
    }
    Ok(Some(s.chars().take(max_chars).collect()))
}

pub(super) fn validate_optional_year(year: Option<i32>) -> Result<(), CoreError> {
    if let Some(y) = year
        && !(MIN_MEDIA_YEAR..=MAX_MEDIA_YEAR).contains(&y)
    {
        return Err(CoreError::validation(
            format!("year must be between {MIN_MEDIA_YEAR} and {MAX_MEDIA_YEAR}"),
            Some("year"),
        ));
    }
    Ok(())
}

pub(super) fn validate_optional_tvdb_id(tvdb_id: Option<i32>) -> Result<(), CoreError> {
    if let Some(v) = tvdb_id
        && v <= 0
    {
        return Err(CoreError::validation(
            "tvdb_id must be a positive integer",
            Some("tvdb_id"),
        ));
    }
    Ok(())
}

pub(super) fn validate_optional_imdb_id(raw: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(cleaned) = clean_opt_single_line(raw, MAX_IMDB_CHARS, "imdb_id")? else {
        return Ok(None);
    };
    let rest = cleaned.strip_prefix("tt").unwrap_or("");
    if !(5..=12).contains(&rest.len()) || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CoreError::validation(
            "imdb_id must match format 'tt' followed by 5-12 digits",
            Some("imdb_id"),
        ));
    }
    Ok(Some(cleaned))
}

pub(super) fn normalize_seasons(raw: &[i32]) -> Result<Vec<i32>, CoreError> {
    let mut set = BTreeSet::new();
    for &sn in raw {
        if !(0..=MAX_SEASON_NUMBER).contains(&sn) {
            return Err(CoreError::validation(
                format!("season_number must be between 0 and {MAX_SEASON_NUMBER}"),
                Some("seasons"),
            ));
        }
        set.insert(sn);
    }
    Ok(set.into_iter().collect())
}

pub(super) async fn update_request_seasons_status_tx<C: ConnectionTrait>(
    conn: &C,
    request_id: i64,
    status: RequestStatus,
    now: DateTime<FixedOffset>,
) -> Result<(), CoreError> {
    media_request_seasons::Entity::update_many()
        .col_expr(
            media_request_seasons::Column::Status,
            Expr::value(status.as_str().to_string()),
        )
        .col_expr(media_request_seasons::Column::UpdatedAt, Expr::value(now))
        .filter(media_request_seasons::Column::RequestId.eq(request_id))
        .exec(conn)
        .await?;
    Ok(())
}

pub(super) async fn validate_target_library_tx<C: ConnectionTrait>(
    conn: &C,
    lib_id: i64,
    media_type: MediaType,
) -> Result<(), CoreError> {
    let Some(lib) = libraries::Entity::find_by_id(lib_id).one(conn).await? else {
        return Err(CoreError::validation(
            format!("Target library {lib_id} does not exist"),
            Some("target_library_id"),
        ));
    };
    if lib.media_type != media_type.as_str() {
        return Err(CoreError::validation(
            format!(
                "Target library '{}' expects '{}', incompatible with '{}'",
                lib.name,
                lib.media_type,
                media_type.as_str()
            ),
            Some("target_library_id"),
        ));
    }
    Ok(())
}

pub(super) async fn validate_quality_profile_tx<C: ConnectionTrait>(
    conn: &C,
    pid: QualityProfileId,
    media_type: MediaType,
) -> Result<(), CoreError> {
    let Some(prof) = quality_profiles::Entity::find_by_id(pid.as_i64())
        .one(conn)
        .await?
    else {
        return Err(CoreError::validation(
            format!("Quality profile {} does not exist", pid.as_i64()),
            Some("quality_profile_id"),
        ));
    };
    if !profile_matches_media_type(&prof.media_type, media_type) {
        return Err(CoreError::validation(
            format!(
                "Quality profile '{}' ({}) is incompatible with '{}'",
                prof.name,
                prof.media_type,
                media_type.as_str()
            ),
            Some("quality_profile_id"),
        ));
    }
    Ok(())
}

/// Resolves an existing local catalog `media_item_id` by TMDB ID, with TVDB fallback for TV/Anime.
pub(super) async fn resolve_existing_media_item_id_conn<C: ConnectionTrait>(
    conn: &C,
    media_type: MediaType,
    tmdb_id: i32,
    tvdb_id: Option<i32>,
) -> Result<Option<i64>, CoreError> {
    let provider = ExternalIdProvider::tmdb_for(media_type);
    if tmdb_id > 0
        && let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(tmdb_id.to_string()))
            .one(conn)
            .await?
    {
        return Ok(Some(row.media_item_id));
    }
    if media_type != MediaType::Movie
        && let Some(tid) = tvdb_id.filter(|&v| v > 0)
        && let Some(row) = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::Tvdb.as_str()))
            .filter(media_external_ids::Column::ExternalId.eq(tid.to_string()))
            .one(conn)
            .await?
    {
        return Ok(Some(row.media_item_id));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn ensure_no_conflict_or_already_available_tx<C: ConnectionTrait>(
    conn: &C,
    media_type: MediaType,
    tmdb_id: i32,
    profile_id: QualityProfileId,
    existing_media_item_id: Option<i64>,
    resolved_seasons: &[i32],
    exclude_request_id: Option<i64>,
) -> Result<(), CoreError> {
    let (_, scope_types) = request_target_media_scope(media_type);
    let mut query = media_requests::Entity::find()
        .filter(media_requests::Column::MediaType.is_in(scope_types.iter().copied()))
        .filter(media_requests::Column::TmdbId.eq(tmdb_id))
        .filter(media_requests::Column::QualityProfileId.eq(profile_id.as_i64()))
        .filter(media_requests::Column::Status.is_in([
            RequestStatus::Pending.as_str(),
            RequestStatus::Approved.as_str(),
            RequestStatus::Processing.as_str(),
            RequestStatus::PartiallyAvailable.as_str(),
            RequestStatus::Available.as_str(),
        ]));
    if let Some(ex_id) = exclude_request_id {
        query = query.filter(media_requests::Column::Id.ne(ex_id));
    }
    let active_same_profile = query.all(conn).await?;

    match media_type {
        MediaType::Movie => {
            if let Some(mid) = existing_media_item_id {
                let available = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(mid))
                    .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
                    .all(conn)
                    .await?
                    .into_iter()
                    .any(|t| t.file_count > 0);
                if available {
                    return Err(CoreError::Conflict(
                        "This movie is already available in the selected quality profile"
                            .to_string(),
                    ));
                }
            }
            if !active_same_profile.is_empty() {
                return Err(CoreError::Conflict(
                    "An active request already exists for this movie and quality profile"
                        .to_string(),
                ));
            }
        }
        MediaType::Series | MediaType::Anime => {
            let req_ids: Vec<i64> = active_same_profile.iter().map(|r| r.id).collect();
            if !req_ids.is_empty() {
                let mut existing_seasons: HashSet<i32> = HashSet::new();
                for chunk in req_ids.chunks(SQL_IN_CHUNK_SIZE) {
                    let rows = media_request_seasons::Entity::find()
                        .filter(media_request_seasons::Column::RequestId.is_in(chunk.to_vec()))
                        .all(conn)
                        .await?;
                    for s in rows {
                        existing_seasons.insert(s.season_number);
                    }
                }
                let overlap: Vec<i32> = resolved_seasons
                    .iter()
                    .copied()
                    .filter(|sn| existing_seasons.contains(sn))
                    .collect();
                if !overlap.is_empty() {
                    let joined = overlap
                        .iter()
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(CoreError::Conflict(format!(
                        "Season(s) {joined} already have an active request for this quality profile"
                    )));
                }
            }

            // Reject if any requested season is already 100% available across any target with this profile.
            if let Some(mid) = existing_media_item_id {
                let matching_targets = version_targets::Entity::find()
                    .filter(version_targets::Column::MediaItemId.eq(mid))
                    .filter(version_targets::Column::QualityProfileId.eq(profile_id.as_i64()))
                    .all(conn)
                    .await?;
                if !matching_targets.is_empty() {
                    let target_ids: Vec<i64> = matching_targets.iter().map(|t| t.id).collect();
                    let all_eps = episodes::Entity::find()
                        .filter(episodes::Column::MediaItemId.eq(mid))
                        .all(conn)
                        .await?;
                    let mut have_by_target: HashMap<i64, HashSet<i64>> = HashMap::new();
                    for chunk in target_ids.chunks(SQL_IN_CHUNK_SIZE) {
                        let vtes = version_target_episodes::Entity::find()
                            .filter(
                                version_target_episodes::Column::VersionTargetId
                                    .is_in(chunk.to_vec()),
                            )
                            .filter(version_target_episodes::Column::HasFile.eq(true))
                            .all(conn)
                            .await?;
                        for v in vtes {
                            have_by_target
                                .entry(v.version_target_id)
                                .or_default()
                                .insert(v.episode_id);
                        }
                    }
                    let mut already_avail = Vec::new();
                    for &sn in resolved_seasons {
                        let s_eps: Vec<i64> = all_eps
                            .iter()
                            .filter(|e| e.season_number == sn)
                            .map(|e| e.id)
                            .collect();
                        if !s_eps.is_empty()
                            && matching_targets.iter().any(|vt| {
                                have_by_target
                                    .get(&vt.id)
                                    .is_some_and(|have| s_eps.iter().all(|id| have.contains(id)))
                            })
                        {
                            already_avail.push(sn);
                        }
                    }
                    if !already_avail.is_empty() {
                        let joined = already_avail
                            .iter()
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Err(CoreError::Conflict(format!(
                            "Season(s) {joined} are already available in the selected quality profile"
                        )));
                    }
                }
            }
        }
    }

    Ok(())
}
