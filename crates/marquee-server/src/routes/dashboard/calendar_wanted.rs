//! Wanted (missing/cutoff) and calendar / RFC 5545 iCalendar feed HTTP endpoints.
//!
//! Owns `GET /wanted/*`, `GET /calendar`, `GET/POST /calendar/feed-token*`, and
//! `GET /calendar/feed.ics`. Does *not* own token persistence (`marquee-core::auth`) or SQL
//! projection (`marquee-core::read_models`).
//! Invariants: `feed-token` routes require interactive `SessionCalendarView`; `GET` handlers are
//! strictly read-only; ICS feed caps range at 366 days and rate-limits by verified `UserId`.

use super::*;

#[derive(Debug, Serialize, ToSchema)]
pub struct CalendarEntryResponse {
    pub event_kind: String,
    pub date: String,
    pub media_item_id: MediaItemId,
    pub version_target_id: VersionTargetId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub poster_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub monitored: bool,
    pub has_file: bool,
}

impl From<CalendarEntryView> for CalendarEntryResponse {
    fn from(v: CalendarEntryView) -> Self {
        Self {
            event_kind: v.event_kind,
            date: v.date,
            media_item_id: v.media_item_id,
            version_target_id: v.version_target_id,
            library_id: v.library_id,
            media_type: v.media_type,
            title: v.title,
            poster_url: v.poster_url,
            poster_rev: v.poster_rev,
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            episode_title: v.episode_title,
            monitored: v.monitored,
            has_file: v.has_file,
        }
    }
}


#[derive(Debug, Deserialize, IntoParams)]
pub struct WantedQueryParams {
    pub library_id: Option<i64>,
    pub media_type: Option<MediaType>,
    #[serde(default)]
    pub include_unreleased: bool,
    pub page: Option<u64>,
    pub page_size: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WantedItemResponse {
    pub version_target_id: VersionTargetId,
    pub media_item_id: MediaItemId,
    pub library_id: LibraryId,
    pub media_type: MediaType,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poster_rev: Option<String>,
    pub episode_id: Option<EpisodeId>,
    pub season_number: Option<i32>,
    pub episode_number: Option<i32>,
    pub episode_title: Option<String>,
    pub air_date: Option<String>,
    pub best_resolution: Option<String>,
    pub cutoff_met: bool,
}

impl From<WantedItemView> for WantedItemResponse {
    fn from(v: WantedItemView) -> Self {
        Self {
            version_target_id: v.version_target_id,
            media_item_id: v.media_item_id,
            library_id: v.library_id,
            media_type: v.media_type,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            poster_rev: v.poster_rev,
            episode_id: v.episode_id,
            season_number: v.season_number,
            episode_number: v.episode_number,
            episode_title: v.episode_title,
            air_date: v.air_date,
            best_resolution: v.best_resolution,
            cutoff_met: v.cutoff_met,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WantedListResponse {
    pub items: Vec<WantedItemResponse>,
    pub total: u64,
    pub page: u64,
    pub page_size: u64,
    pub has_more: bool,
}

impl From<WantedPageResponse> for WantedListResponse {
    fn from(p: WantedPageResponse) -> Self {
        Self {
            items: p.items.into_iter().map(Into::into).collect(),
            total: p.total,
            page: p.page,
            page_size: p.page_size,
            has_more: p.has_more,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct CalendarQueryParams {
    /// Inclusive start date (`YYYY-MM-DD`). Defaults to today.
    pub start: Option<String>,
    /// Inclusive end date (`YYYY-MM-DD`). Defaults to `start + 30 days`.
    pub end: Option<String>,
    #[serde(default)]
    pub include_unmonitored: bool,
}

#[derive(Deserialize, IntoParams)]
pub struct CalendarIcsQueryParams {
    /// Inclusive start date (`YYYY-MM-DD`). Defaults to today.
    pub start: Option<String>,
    /// Inclusive end date (`YYYY-MM-DD`). Defaults to `start + 30 days`.
    pub end: Option<String>,
    #[serde(default)]
    pub include_unmonitored: bool,
    /// Optional dedicated rotatable calendar feed token for iCal subscriptions.
    pub token: Option<String>,
}

impl std::fmt::Debug for CalendarIcsQueryParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarIcsQueryParams")
            .field("start", &self.start)
            .field("end", &self.end)
            .field("include_unmonitored", &self.include_unmonitored)
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct CalendarFeedTokenStatusResponse {
    pub token: Option<String>,
}

impl std::fmt::Debug for CalendarFeedTokenStatusResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarFeedTokenStatusResponse")
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct CalendarFeedTokenResponse {
    pub token: String,
}

impl std::fmt::Debug for CalendarFeedTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CalendarFeedTokenResponse")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// Authorizes `GET /api/v1/calendar/feed.ics` via either:
/// 1. `?token=<per_user_feed_token>` matched by indexed SHA-256 `token_hash` lookup against
///    `user_calendar_tokens` plus live user enabled + `calendar.view` status (F-09), OR
/// 2. Standard `AuthUser` (cookie / Bearer / X-Api-Key) with `calendar.view` permission.
pub(super) struct CalendarFeedAccess(pub UserId);

impl FromRequestParts<Arc<ServerState>> for CalendarFeedAccess {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<ServerState>,
    ) -> Result<Self, Self::Rejection> {
        let query_token = parts.uri.query().and_then(|q| {
            form_urlencoded::parse(q.as_bytes())
                .find(|(k, _)| k.eq_ignore_ascii_case("token"))
                .map(|(_, v)| v.into_owned())
        });
        if let Some(raw_token) = query_token {
            let req_ctx = parts.extensions.get::<RequestContext>().cloned();
            let req_path = parts
                .extensions
                .get::<OriginalUri>()
                .map(|u| u.0.path().to_string())
                .unwrap_or_else(|| parts.uri.path().to_string());
            crate::middleware::reject_if_credential_rate_limited(
                state,
                req_ctx.as_ref(),
                "calendar_token",
                &req_path,
            )
            .await?;
            let trimmed = raw_token.trim();
            if !trimmed.is_empty()
                && let Some(user_id) = state
                    .runtime
                    .auth
                    .verify_user_calendar_feed_token(trimmed)
                    .await?
            {
                tracing::Span::current().record("user_id", tracing::field::display(&user_id));
                return Ok(Self(user_id));
            }
            tracing::warn!(
                auth_source = "calendar_token",
                path = %req_path,
                "rejected invalid or revoked calendar feed token"
            );
            return Err(check_failed_credential_rate_limit(
                state,
                req_ctx.as_ref(),
                "calendar_token",
                &req_path,
                ApiError::Unauthorized("Invalid calendar feed token".to_string()),
            )
            .await);
        }

        let AuthUser(principal) = AuthUser::from_request_parts(parts, state).await?;
        principal.require_permission("calendar.view")?;
        Ok(Self(principal.user_id))
    }
}


fn parse_calendar_range(params: &CalendarQueryParams) -> Result<(NaiveDate, NaiveDate), ApiError> {
    let today = Utc::now().date_naive();
    let start = match params.start.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| ApiError::BadRequest("Invalid start date (expected YYYY-MM-DD)".into()))?,
        None => today,
    };
    let end = match params.end.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .map_err(|_| ApiError::BadRequest("Invalid end date (expected YYYY-MM-DD)".into()))?,
        None => start
            .checked_add_days(chrono::Days::new(30))
            .ok_or_else(|| ApiError::BadRequest("start date is out of supported range".into()))?,
    };
    if end < start {
        return Err(ApiError::BadRequest("end date must be on or after start date".into()));
    }
    if (end - start).num_days() > 366 {
        return Err(ApiError::BadRequest("Calendar date range cannot exceed 366 days".into()));
    }
    Ok((start, end))
}


#[utoipa::path(
    get,
    path = "/wanted/missing",
    tag = "Wanted",
    params(WantedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated missing monitored movies and episodes", body = WantedListResponse),
        (status = 400, description = "Invalid pagination parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn wanted_missing(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(params): Query<WantedQueryParams>,
) -> Result<Json<WantedListResponse>, ApiError> {
    state
        .check_interactive_rate_limit("wanted.missing", principal.user_id)
        .await?;
    if params.page.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation("page", "page exceeds maximum allowed int64 value"));
    }
    if params.page_size.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation(
            "page_size",
            "page_size exceeds maximum allowed int64 value",
        ));
    }
    let res = state
        .runtime
        .read_models
        .wanted_missing(WantedFilter {
            library_id: params.library_id.map(LibraryId::new),
            media_type: params.media_type,
            media_types: None,
            include_unreleased: params.include_unreleased,
            page: params.page,
            page_size: params.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/wanted/cutoff",
    tag = "Wanted",
    params(WantedQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Paginated cutoff-unmet movies and episodes", body = WantedListResponse),
        (status = 400, description = "Invalid pagination parameter", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn wanted_cutoff(
    State(state): State<Arc<ServerState>>,
    RequireLibraryView(principal): RequireLibraryView,
    Query(params): Query<WantedQueryParams>,
) -> Result<Json<WantedListResponse>, ApiError> {
    state
        .check_interactive_rate_limit("wanted.cutoff", principal.user_id)
        .await?;
    if params.page.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation("page", "page exceeds maximum allowed int64 value"));
    }
    if params.page_size.is_some_and(|v| v > i64::MAX as u64) {
        return Err(ApiError::validation(
            "page_size",
            "page_size exceeds maximum allowed int64 value",
        ));
    }
    let res = state
        .runtime
        .read_models
        .wanted_cutoff(WantedFilter {
            library_id: params.library_id.map(LibraryId::new),
            media_type: params.media_type,
            media_types: None,
            include_unreleased: params.include_unreleased,
            page: params.page,
            page_size: params.page_size,
        })
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/calendar",
    tag = "Calendar",
    params(CalendarQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Calendar events in date range", body = [CalendarEntryResponse]),
        (status = 400, description = "Invalid date range", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_calendar(
    State(state): State<Arc<ServerState>>,
    RequireCalendarView(principal): RequireCalendarView,
    Query(params): Query<CalendarQueryParams>,
) -> Result<Json<Vec<CalendarEntryResponse>>, ApiError> {
    state
        .check_interactive_rate_limit("calendar.list", principal.user_id)
        .await?;
    let (start, end) = parse_calendar_range(&params)?;
    let entries = state
        .runtime
        .read_models
        .calendar(start, end, params.include_unmonitored)
        .await?;
    Ok(Json(entries.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/calendar/feed-token",
    tag = "Calendar",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current user's personal calendar iCal feed token (null if not yet generated)", body = CalendarFeedTokenStatusResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session and calendar.view permission", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_calendar_feed_token(
    State(state): State<Arc<ServerState>>,
    SessionCalendarView(principal): SessionCalendarView,
) -> Result<Json<CalendarFeedTokenStatusResponse>, ApiError> {
    let token = state
        .runtime
        .auth
        .get_user_calendar_feed_token(principal.user_id)
        .await?;
    Ok(Json(CalendarFeedTokenStatusResponse { token }))
}

#[utoipa::path(
    post,
    path = "/calendar/feed-token/rotate",
    tag = "Calendar",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Minted or rotated personal calendar iCal feed token", body = CalendarFeedTokenResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with calendar.view permission", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn rotate_calendar_feed_token(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionCalendarView(principal): SessionCalendarView,
) -> Result<Json<CalendarFeedTokenResponse>, ApiError> {
    state
        .check_ops_rate_limit("calendar.rotate_token", principal.user_id)
        .await?;
    let token = state
        .runtime
        .auth
        .rotate_user_calendar_feed_token(principal.user_id, &ctx.audit_context())
        .await?;
    Ok(Json(CalendarFeedTokenResponse { token }))
}

#[utoipa::path(
    get,
    path = "/calendar/feed.ics",
    tag = "Calendar",
    params(CalendarIcsQueryParams),
    security((), ("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "RFC 5545 iCalendar feed", content_type = "text/calendar", body = String),
        (status = 400, description = "Invalid date range", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_calendar_ics(
    State(state): State<Arc<ServerState>>,
    CalendarFeedAccess(user_id): CalendarFeedAccess,
    Query(params): Query<CalendarIcsQueryParams>,
) -> Result<impl IntoResponse, ApiError> {
    state
        .check_interactive_rate_limit("calendar.ics", user_id)
        .await?;
    let (start, end) = parse_calendar_range(&CalendarQueryParams {
        start: params.start,
        end: params.end,
        include_unmonitored: params.include_unmonitored,
    })?;
    let ics = state
        .runtime
        .read_models
        .calendar_ics(start, end, params.include_unmonitored)
        .await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "inline; filename=\"marquee-calendar.ics\"",
            ),
        ],
        ics,
    ))
}

