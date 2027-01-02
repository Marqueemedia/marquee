//! Movie Night Matchmaker HTTP routes: household picker, Watchlist Venn overlap, and
//! ephemeral SSE swipe rooms (`/discover/matchmaker/*`).
//!
//! Delegates `ReadDb` overlap queries to `ReadModelService` and ephemeral room lifecycle to
//! `MatchmakerService`. Does *not* own persistent DB tables or global `OnceLock` state.
//! Invariants: read routes require `RequireDiscoverView` (`library.view || requests.create`);
//! room mutations require interactive `SessionDiscoverView` and CSRF checks; room joins are
//! rate-limited per user and IP to block 6-char room-code brute forcing.

use super::*;

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerHouseholdUserResponse {
    pub user_id: UserId,
    pub username: String,
    pub is_self: bool,
    pub share_watch_profile_in_household: bool,
    pub watchlist_count: u64,
}

impl From<marquee_core::MatchmakerHouseholdUser> for MatchmakerHouseholdUserResponse {
    fn from(v: marquee_core::MatchmakerHouseholdUser) -> Self {
        Self {
            user_id: v.user_id,
            username: v.username,
            is_self: v.is_self,
            share_watch_profile_in_household: v.share_watch_profile_in_household,
            watchlist_count: v.watchlist_count,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerOverlapItemResponse {
    pub media_type: String,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub imdb_rating: Option<f64>,
    pub tmdb_rating: Option<f64>,
    pub is_available_now: bool,
    pub media_item_id: Option<MediaItemId>,
    pub shared_user_ids: Vec<UserId>,
    pub shared_usernames: Vec<String>,
    pub shared_user_count: u32,
    pub source: String,
}

impl From<marquee_core::MatchmakerOverlapItem> for MatchmakerOverlapItemResponse {
    fn from(v: marquee_core::MatchmakerOverlapItem) -> Self {
        Self {
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            title: v.title,
            year: v.year,
            overview: v.overview,
            poster_url: v.poster_url,
            backdrop_url: v.backdrop_url,
            runtime_mins: v.runtime_mins,
            genres: v.genres,
            imdb_rating: v.imdb_rating,
            tmdb_rating: v.tmdb_rating,
            is_available_now: v.is_available_now,
            media_item_id: v.media_item_id,
            shared_user_ids: v.shared_user_ids,
            shared_usernames: v.shared_usernames,
            shared_user_count: v.shared_user_count,
            source: v.source,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct MatchmakerOverlapQueryParams {
    /// Comma-separated UUIDs of household users (caller is auto-included).
    pub user_ids: Option<String>,
    /// Optional media type filter: `movie`, `tv`, or `all`.
    pub media_type: Option<String>,
    /// When `true`, return only titles currently available on the server.
    #[serde(default)]
    pub available_only: bool,
    /// Optional maximum runtime in minutes (`1..=1000`).
    pub max_runtime_mins: Option<i32>,
    /// Optional exact genre name filter (case-insensitive).
    pub genre: Option<String>,
    /// Maximum number of overlap cards to return (`1..=50`, default `30`).
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerOverlapResponse {
    pub participants: Vec<MatchmakerHouseholdUserResponse>,
    pub items: Vec<MatchmakerOverlapItemResponse>,
}

impl From<marquee_core::MatchmakerOverlapResponseView> for MatchmakerOverlapResponse {
    fn from(v: marquee_core::MatchmakerOverlapResponseView) -> Self {
        Self {
            participants: v.participants.into_iter().map(Into::into).collect(),
            items: v.items.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MatchmakerVoteChoiceDto {
    Yes,
    Maybe,
    Pass,
}

impl From<MatchmakerVoteChoiceDto> for marquee_core::MatchmakerVoteChoice {
    fn from(v: MatchmakerVoteChoiceDto) -> Self {
        match v {
            MatchmakerVoteChoiceDto::Yes => Self::Yes,
            MatchmakerVoteChoiceDto::Maybe => Self::Maybe,
            MatchmakerVoteChoiceDto::Pass => Self::Pass,
        }
    }
}

impl From<marquee_core::MatchmakerVoteChoice> for MatchmakerVoteChoiceDto {
    fn from(v: marquee_core::MatchmakerVoteChoice) -> Self {
        match v {
            marquee_core::MatchmakerVoteChoice::Yes => Self::Yes,
            marquee_core::MatchmakerVoteChoice::Maybe => Self::Maybe,
            marquee_core::MatchmakerVoteChoice::Pass => Self::Pass,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMatchmakerRoomBody {
    #[serde(default)]
    pub seed_user_ids: Vec<UserId>,
    pub media_type: Option<String>,
    #[serde(default)]
    pub available_only: bool,
    pub max_runtime_mins: Option<i32>,
    pub genre: Option<String>,
    #[serde(default)]
    pub deck_size: Option<u32>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CastMatchmakerVoteBody {
    pub media_type: String,
    pub tmdb_id: i32,
    pub choice: MatchmakerVoteChoiceDto,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerParticipantResponse {
    pub user_id: UserId,
    pub username: String,
    pub is_host: bool,
    pub votes_cast: u32,
}

impl From<marquee_core::MatchmakerParticipantView> for MatchmakerParticipantResponse {
    fn from(v: marquee_core::MatchmakerParticipantView) -> Self {
        Self {
            user_id: v.user_id,
            username: v.username,
            is_host: v.is_host,
            votes_cast: v.votes_cast,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerMatchResponse {
    pub media_type: String,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub poster_url: Option<String>,
    pub media_item_id: Option<MediaItemId>,
    pub is_available_now: bool,
    pub matched_at: DateTime<Utc>,
}

impl From<marquee_core::MatchmakerMatchView> for MatchmakerMatchResponse {
    fn from(v: marquee_core::MatchmakerMatchView) -> Self {
        Self {
            media_type: v.media_type,
            tmdb_id: v.tmdb_id,
            title: v.title,
            year: v.year,
            poster_url: v.poster_url,
            media_item_id: v.media_item_id,
            is_available_now: v.is_available_now,
            matched_at: v.matched_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MatchmakerRoomResponse {
    pub code: String,
    pub host_user_id: UserId,
    pub created_at: DateTime<Utc>,
    pub closed: bool,
    pub participants: Vec<MatchmakerParticipantResponse>,
    pub deck: Vec<MatchmakerOverlapItemResponse>,
    pub my_votes: std::collections::HashMap<String, MatchmakerVoteChoiceDto>,
    pub matches: Vec<MatchmakerMatchResponse>,
}

impl From<marquee_core::MatchmakerRoomView> for MatchmakerRoomResponse {
    fn from(v: marquee_core::MatchmakerRoomView) -> Self {
        Self {
            code: v.code,
            host_user_id: v.host_user_id,
            created_at: v.created_at,
            closed: v.closed,
            participants: v.participants.into_iter().map(Into::into).collect(),
            deck: v.deck.into_iter().map(Into::into).collect(),
            my_votes: v
                .my_votes
                .into_iter()
                .map(|(k, choice)| (k, choice.into()))
                .collect(),
            matches: v.matches.into_iter().map(Into::into).collect(),
        }
    }
}

fn parse_user_ids_csv(raw: Option<&str>) -> Result<Vec<UserId>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for part in s.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(ApiError::validation(
                "user_ids",
                "user_ids must not contain empty entries",
            ));
        }
        let parsed = token.parse::<UserId>().map_err(|_| {
            ApiError::validation("user_ids", format!("Invalid user UUID '{token}'"))
        })?;
        ids.push(parsed);
        if ids.len() > 16 {
            return Err(ApiError::validation(
                "user_ids",
                "Too many user_ids supplied (maximum 16)",
            ));
        }
    }
    Ok(ids)
}

#[utoipa::path(
    get,
    path = "/discover/matchmaker/users",
    tag = "Discover",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Active opted-in household users eligible for Matchmaker", body = [MatchmakerHouseholdUserResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
pub(super) async fn list_matchmaker_users(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
) -> Result<Json<Vec<MatchmakerHouseholdUserResponse>>, ApiError> {
    let users = state
        .runtime
        .read_models
        .list_matchmaker_household_users(&principal)
        .await?;
    Ok(Json(users.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/discover/matchmaker/overlap",
    tag = "Discover",
    params(MatchmakerOverlapQueryParams),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Unwatched watchlist and personal-list overlap across selected household users", body = MatchmakerOverlapResponse),
        (status = 400, description = "Invalid user selection or filters", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden or selected user opted out", body = ErrorEnvelope),
        (status = 404, description = "Selected user not found or disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_matchmaker_overlap(
    State(state): State<Arc<ServerState>>,
    RequireDiscoverView(principal): RequireDiscoverView,
    Query(params): Query<MatchmakerOverlapQueryParams>,
) -> Result<Json<MatchmakerOverlapResponse>, ApiError> {
    state
        .check_interactive_rate_limit("matchmaker.overlap", principal.user_id)
        .await?;
    validate_opt_filter_text("media_type", params.media_type.as_deref())?;
    validate_opt_filter_text("genre", params.genre.as_deref())?;
    let user_ids = parse_user_ids_csv(params.user_ids.as_deref())?;
    let res = state
        .runtime
        .read_models
        .matchmaker_watchlist_overlap(
            &principal,
            &marquee_core::MatchmakerOverlapQuery {
                user_ids,
                media_type: params.media_type,
                available_only: params.available_only,
                max_runtime_mins: params.max_runtime_mins,
                genre: params.genre,
                limit: params.limit.unwrap_or(30),
            },
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/discover/matchmaker/rooms",
    tag = "Discover",
    request_body = CreateMatchmakerRoomBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Ephemeral Matchmaker swipe room created", body = MatchmakerRoomResponse),
        (status = 400, description = "Invalid filters or empty deck", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or invited user opted out", body = ErrorEnvelope),
        (status = 404, description = "Invited user not found or disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limit or max active rooms reached", body = ErrorEnvelope)
    )
)]
pub(super) async fn create_matchmaker_room(
    State(state): State<Arc<ServerState>>,
    SessionDiscoverView(principal): SessionDiscoverView,
    Json(body): Json<CreateMatchmakerRoomBody>,
) -> Result<(StatusCode, Json<MatchmakerRoomResponse>), ApiError> {
    state
        .check_interactive_rate_limit("matchmaker.room_create", principal.user_id)
        .await?;
    if body.seed_user_ids.len() > 16 {
        return Err(ApiError::validation(
            "seed_user_ids",
            "Too many seed_user_ids supplied (maximum 16)",
        ));
    }
    validate_opt_filter_text("media_type", body.media_type.as_deref())?;
    validate_opt_filter_text("genre", body.genre.as_deref())?;
    let room = state
        .runtime
        .matchmaker
        .create_room(
            &principal,
            marquee_core::CreateMatchmakerRoomInput {
                seed_user_ids: body.seed_user_ids,
                media_type: body.media_type,
                available_only: body.available_only,
                max_runtime_mins: body.max_runtime_mins,
                genre: body.genre,
                deck_size: body.deck_size.unwrap_or(18) as usize,
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(room.into())))
}

#[utoipa::path(
    get,
    path = "/discover/matchmaker/rooms/{code}",
    tag = "Discover",
    params(("code" = String, Path, description = "6-character Matchmaker room code")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Current Matchmaker room snapshot for joined participant", body = MatchmakerRoomResponse),
        (status = 400, description = "Invalid room code format", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or caller has not joined room", body = ErrorEnvelope),
        (status = 404, description = "Room not found or expired", body = ErrorEnvelope)
    )
)]
pub(super) async fn get_matchmaker_room(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionDiscoverView(principal): SessionDiscoverView,
    Path(code): Path<String>,
) -> Result<Json<MatchmakerRoomResponse>, ApiError> {
    state
        .check_interactive_rate_limit("matchmaker.room_get", principal.user_id)
        .await?;
    match state.runtime.matchmaker.get_room(&principal, &code).await {
        Ok(room) => Ok(Json(room.into())),
        Err(err @ (marquee_core::CoreError::NotFound(_) | marquee_core::CoreError::Validation { .. })) => {
            state
                .check_ops_rate_limit("matchmaker.room_join", principal.user_id)
                .await?;
            if let Some(ip) = ctx.client_ip_string()
                && !state
                    .ops_rate_limiter
                    .allow("matchmaker.room_join_ip", &ip)
                    .await
            {
                return Err(ApiError::TooManyRequests(
                    "Too many room lookup attempts; please wait and try again".to_string(),
                ));
            }
            Err(err.into())
        }
        Err(err) => Err(err.into()),
    }
}

#[utoipa::path(
    post,
    path = "/discover/matchmaker/rooms/{code}/join",
    tag = "Discover",
    params(("code" = String, Path, description = "6-character Matchmaker room code")),
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Joined Matchmaker room", body = MatchmakerRoomResponse),
        (status = 400, description = "Invalid room code format", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Room not found or expired", body = ErrorEnvelope),
        (status = 409, description = "Room is full", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
pub(super) async fn join_matchmaker_room(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionDiscoverView(principal): SessionDiscoverView,
    Path(code): Path<String>,
) -> Result<Json<MatchmakerRoomResponse>, ApiError> {
    state
        .check_ops_rate_limit("matchmaker.room_join", principal.user_id)
        .await?;
    if let Some(ip) = ctx.client_ip_string()
        && !state
            .ops_rate_limiter
            .allow("matchmaker.room_join_ip", &ip)
            .await
    {
        return Err(ApiError::TooManyRequests(
            "Too many room join attempts; please wait and try again".to_string(),
        ));
    }
    let room = state.runtime.matchmaker.join_room(&principal, &code).await?;
    Ok(Json(room.into()))
}

#[utoipa::path(
    post,
    path = "/discover/matchmaker/rooms/{code}/vote",
    tag = "Discover",
    params(("code" = String, Path, description = "6-character Matchmaker room code")),
    request_body = CastMatchmakerVoteBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Vote recorded and updated room state returned", body = MatchmakerRoomResponse),
        (status = 400, description = "Invalid room code, media_type, or tmdb_id", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or caller has not joined room", body = ErrorEnvelope),
        (status = 404, description = "Room or card not found", body = ErrorEnvelope)
    )
)]
pub(super) async fn vote_matchmaker_room(
    State(state): State<Arc<ServerState>>,
    SessionDiscoverView(principal): SessionDiscoverView,
    Path(code): Path<String>,
    Json(body): Json<CastMatchmakerVoteBody>,
) -> Result<Json<MatchmakerRoomResponse>, ApiError> {
    state
        .check_interactive_rate_limit("matchmaker.room_vote", principal.user_id)
        .await?;
    let room = state
        .runtime
        .matchmaker
        .cast_vote(
            &principal,
            &code,
            &body.media_type,
            body.tmdb_id,
            body.choice.into(),
        )
        .await?;
    Ok(Json(room.into()))
}

#[utoipa::path(
    post,
    path = "/discover/matchmaker/rooms/{code}/leave",
    tag = "Discover",
    params(("code" = String, Path, description = "6-character Matchmaker room code")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Left or closed Matchmaker room"),
        (status = 400, description = "Invalid room code format", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required or caller is not in room", body = ErrorEnvelope),
        (status = 404, description = "Room not found or expired", body = ErrorEnvelope)
    )
)]
pub(super) async fn leave_matchmaker_room(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionDiscoverView(principal): SessionDiscoverView,
    Path(code): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("matchmaker.room_leave", principal.user_id)
        .await?;
    match state.runtime.matchmaker.leave_room(&principal, &code).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(err @ (marquee_core::CoreError::NotFound(_) | marquee_core::CoreError::Validation { .. })) => {
            state
                .check_ops_rate_limit("matchmaker.room_join", principal.user_id)
                .await?;
            if let Some(ip) = ctx.client_ip_string()
                && !state
                    .ops_rate_limiter
                    .allow("matchmaker.room_join_ip", &ip)
                    .await
            {
                return Err(ApiError::TooManyRequests(
                    "Too many room lookup attempts; please wait and try again".to_string(),
                ));
            }
            Err(err.into())
        }
        Err(err) => Err(err.into()),
    }
}
