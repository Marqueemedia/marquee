//! Self-service "Marquee Rewind" personal watch recap HTTP endpoint (`GET /account/rewind`).
//!
//! Delegates strictly `ReadDb` aggregations and privacy-safe Tastemaker Score computation to
//! `ReadModelService::personal_rewind_for_actor`. Does *not* mutate DB rows or expose other
//! household users' individual watch logs.
//! Invariants: `SelfServiceRead` (`AuthUser`), rate-limited per user.

use super::*;

#[derive(Debug, Deserialize, IntoParams)]
pub struct RewindQueryParams {
    /// Period to summarize: 4-digit year (e.g. `2026`), `year`, `month`, or `all`.
    pub period: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindFormatBucketResponse {
    pub label: String,
    pub count: u64,
    pub pct: f64,
}

impl From<marquee_core::RewindFormatBucket> for RewindFormatBucketResponse {
    fn from(v: marquee_core::RewindFormatBucket) -> Self {
        Self {
            label: v.label,
            count: v.count,
            pct: v.pct,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindGenreBucketResponse {
    pub name: String,
    pub count: u64,
}

impl From<marquee_core::RewindGenreBucket> for RewindGenreBucketResponse {
    fn from(v: marquee_core::RewindGenreBucket) -> Self {
        Self {
            name: v.name,
            count: v.count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindPersonHighlightResponse {
    pub tmdb_person_id: i32,
    pub name: String,
    pub profile_url: Option<String>,
    pub title_count: u64,
}

impl From<marquee_core::RewindPersonHighlight> for RewindPersonHighlightResponse {
    fn from(v: marquee_core::RewindPersonHighlight) -> Self {
        Self {
            tmdb_person_id: v.tmdb_person_id,
            name: v.name,
            profile_url: v.profile_url,
            title_count: v.title_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindTitleHighlightResponse {
    pub media_item_id: MediaItemId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
}

impl From<marquee_core::RewindTitleHighlight> for RewindTitleHighlightResponse {
    fn from(v: marquee_core::RewindTitleHighlight) -> Self {
        Self {
            media_item_id: v.media_item_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindBingeHighlightResponse {
    pub media_item_id: MediaItemId,
    pub title: String,
    pub poster_url: Option<String>,
    pub episodes_watched: u64,
    pub span_days: f64,
    pub episodes_per_day: f64,
}

impl From<marquee_core::RewindBingeHighlight> for RewindBingeHighlightResponse {
    fn from(v: marquee_core::RewindBingeHighlight) -> Self {
        Self {
            media_item_id: v.media_item_id,
            title: v.title,
            poster_url: v.poster_url,
            episodes_watched: v.episodes_watched,
            span_days: v.span_days,
            episodes_per_day: v.episodes_per_day,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindCrowdPleaserResponse {
    pub media_item_id: MediaItemId,
    pub media_type: String,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub distinct_viewers: u64,
    pub total_plays: u64,
}

impl From<marquee_core::RewindCrowdPleaser> for RewindCrowdPleaserResponse {
    fn from(v: marquee_core::RewindCrowdPleaser) -> Self {
        Self {
            media_item_id: v.media_item_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            distinct_viewers: v.distinct_viewers,
            total_plays: v.total_plays,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RewindTastemakerResponse {
    pub requests_fulfilled: u64,
    pub total_household_plays: u64,
    pub distinct_household_viewers: u64,
    pub top_crowd_pleaser: Option<RewindCrowdPleaserResponse>,
}

impl From<marquee_core::RewindTastemakerView> for RewindTastemakerResponse {
    fn from(v: marquee_core::RewindTastemakerView) -> Self {
        Self {
            requests_fulfilled: v.requests_fulfilled,
            total_household_plays: v.total_household_plays,
            distinct_household_viewers: v.distinct_household_viewers,
            top_crowd_pleaser: v.top_crowd_pleaser.map(Into::into),
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PersonalRewindResponse {
    pub period: String,
    pub period_label: String,
    pub available_years: Vec<i32>,
    pub has_watch_history: bool,
    pub total_hours: f64,
    pub titles_completed: u64,
    pub movies_completed: u64,
    pub episodes_completed: u64,
    pub total_plays: u64,
    pub format_mix: Vec<RewindFormatBucketResponse>,
    pub top_genres: Vec<RewindGenreBucketResponse>,
    pub top_actor: Option<RewindPersonHighlightResponse>,
    pub top_director: Option<RewindPersonHighlightResponse>,
    pub fastest_binge: Option<RewindBingeHighlightResponse>,
    pub oldest_release: Option<RewindTitleHighlightResponse>,
    pub newest_release: Option<RewindTitleHighlightResponse>,
    pub tastemaker: RewindTastemakerResponse,
}

impl From<marquee_core::PersonalRewindView> for PersonalRewindResponse {
    fn from(v: marquee_core::PersonalRewindView) -> Self {
        Self {
            period: v.period,
            period_label: v.period_label,
            available_years: v.available_years,
            has_watch_history: v.has_watch_history,
            total_hours: v.total_hours,
            titles_completed: v.titles_completed,
            movies_completed: v.movies_completed,
            episodes_completed: v.episodes_completed,
            total_plays: v.total_plays,
            format_mix: v.format_mix.into_iter().map(Into::into).collect(),
            top_genres: v.top_genres.into_iter().map(Into::into).collect(),
            top_actor: v.top_actor.map(Into::into),
            top_director: v.top_director.map(Into::into),
            fastest_binge: v.fastest_binge.map(Into::into),
            oldest_release: v.oldest_release.map(Into::into),
            newest_release: v.newest_release.map(Into::into),
            tastemaker: v.tastemaker.into(),
        }
    }
}

#[utoipa::path(
    get,
    path = "/account/rewind",
    tag = "Account",
    params(RewindQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Personal watch recap and privacy-safe household Tastemaker score", body = PersonalRewindResponse),
        (status = 400, description = "Invalid period parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_account_rewind(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(params): Query<RewindQueryParams>,
) -> Result<Json<PersonalRewindResponse>, ApiError> {
    state
        .check_interactive_rate_limit("account.rewind", principal.user_id)
        .await?;
    validate_opt_filter_text("period", params.period.as_deref())?;
    let res = state
        .runtime
        .read_models
        .personal_rewind_for_actor(&principal, params.period.as_deref())
        .await?;
    Ok(Json(res.into()))
}
