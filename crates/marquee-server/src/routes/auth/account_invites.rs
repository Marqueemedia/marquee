//! Authenticated user self-service preferences/password and public invite onboarding routes.

use super::*;

#[utoipa::path(
    get,
    path = "/auth/me/preferences",
    tag = "Auth",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Current user UI preferences", body = Value))
)]
pub(super) async fn get_my_preferences(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<Value>, ApiError> {
    let prefs = state
        .runtime
        .iam
        .get_user_preferences(principal.user_id)
        .await?;
    Ok(Json(prefs))
}

#[utoipa::path(
    put,
    path = "/auth/me/preferences",
    tag = "Auth",
    request_body = Value,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Updated user UI preferences", body = Value),
        (status = 400, description = "Preferences payload too large", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope)
    )
)]
pub(super) async fn update_my_preferences(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
    Json(prefs): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if principal.auth_method != AuthMethod::Session {
        return Err(ApiError::Forbidden(
            "User preferences can only be updated from an interactive session".to_string(),
        ));
    }
    let serialized_len = serde_json::to_vec(&prefs).map(|b| b.len()).unwrap_or(usize::MAX);
    if serialized_len > MAX_PREFERENCES_JSON_BYTES {
        return Err(ApiError::BadRequest(format!(
            "Preferences JSON must not exceed {MAX_PREFERENCES_JSON_BYTES} bytes"
        )));
    }
    let updated = state
        .runtime
        .iam
        .update_user_preferences(principal.user_id, prefs)
        .await?;
    Ok(Json(updated))
}


#[derive(Deserialize, ToSchema)]
pub struct ChangePasswordBody {
    #[schema(value_type = Option<String>)]
    pub current_password: Option<SecretString>,
    #[schema(value_type = String)]
    pub new_password: SecretString,
}

impl std::fmt::Debug for ChangePasswordBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangePasswordBody")
            .field(
                "current_password",
                &self.current_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

#[utoipa::path(
    post,
    path = "/auth/change-password",
    tag = "Auth",
    request_body = ChangePasswordBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Password updated and other sessions revoked"),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Current password incorrect", body = ErrorEnvelope),
        (status = 403, description = "Session authentication required", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn change_password(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    SessionUser(principal): SessionUser,
    Json(body): Json<ChangePasswordBody>,
) -> Result<(StatusCode, CookieJar), ApiError> {
    let keep_token = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let lifetime_days = state
        .runtime
        .settings
        .get_auth()
        .await
        .map(|a| a.settings.session_lifetime_days)
        .unwrap_or(30);
    let rotated_token = state
        .runtime
        .auth
        .change_password_and_rotate(
            principal.user_id,
            body.current_password.as_ref().map(|s| s.expose_secret()),
            body.new_password.expose_secret(),
            keep_token.as_deref(),
            Some(lifetime_days),
            ctx.audit_context(),
        )
        .await?;
    let jar = if let Some(new_token) = rotated_token {
        let proxy = state.proxy.snapshot();
        let secure = cookie_is_secure(&ctx, &proxy);
        jar.add(build_session_cookie(
            new_token,
            proxy.cookie_path(),
            secure,
            lifetime_days,
        ))
    } else {
        jar
    };
    Ok((StatusCode::NO_CONTENT, jar))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicInviteStatusDto {
    Active,
    UsedUp,
    Expired,
    Revoked,
}

impl From<InviteStatus> for PublicInviteStatusDto {
    fn from(v: InviteStatus) -> Self {
        match v {
            InviteStatus::Active => Self::Active,
            InviteStatus::UsedUp => Self::UsedUp,
            InviteStatus::Expired => Self::Expired,
            InviteStatus::Revoked => Self::Revoked,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PublicInvitePreviewResponse {
    pub valid: bool,
    pub status: PublicInviteStatusDto,
    pub label: Option<String>,
    pub role_name: String,
    pub allow_local: bool,
    pub allow_plex: bool,
    pub expires_at: Option<DateTime<Utc>>,
    pub remaining_uses: Option<i32>,
    pub target_plex_username: Option<String>,
    pub target_plex_email: Option<String>,
    pub is_plex_targeted: bool,
}

impl From<PublicInvitePreview> for PublicInvitePreviewResponse {
    fn from(v: PublicInvitePreview) -> Self {
        Self {
            valid: v.valid,
            status: v.status.into(),
            label: v.label,
            role_name: v.role_name,
            allow_local: v.allow_local,
            allow_plex: v.allow_plex,
            expires_at: v.expires_at,
            remaining_uses: v.remaining_uses,
            target_plex_username: v.target_plex_username,
            target_plex_email: v.target_plex_email,
            is_plex_targeted: v.is_plex_targeted,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct AcceptLocalInviteBody {
    pub username: String,
    pub email: Option<String>,
    #[schema(value_type = String)]
    pub password: SecretString,
}

impl fmt::Debug for AcceptLocalInviteBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptLocalInviteBody")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[utoipa::path(
    get,
    path = "/auth/invites/{code}",
    tag = "Auth",
    params(("code" = String, Path, description = "Shareable invite token")),
    responses(
        (status = 200, description = "Invite metadata and allowed onboarding methods", body = PublicInvitePreviewResponse),
        (status = 404, description = "Invite not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn preview_invite(
    State(state): State<Arc<ServerState>>,
    Path(code): Path<String>,
) -> Result<Json<PublicInvitePreviewResponse>, ApiError> {
    let preview = state.runtime.invites.preview_invite(&code).await?;
    Ok(Json(preview.into()))
}

#[utoipa::path(
    post,
    path = "/auth/invites/{code}/accept-local",
    tag = "Auth",
    params(("code" = String, Path, description = "Shareable invite token")),
    request_body = AcceptLocalInviteBody,
    responses(
        (status = 201, description = "Account created and session cookie established", body = PrincipalResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Local sign-up not enabled for this invite", body = ErrorEnvelope),
        (status = 404, description = "Invite not found", body = ErrorEnvelope),
        (status = 409, description = "Invite unavailable or username taken", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn accept_local_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
    Json(body): Json<AcceptLocalInviteBody>,
) -> Result<(StatusCode, CookieJar, Json<PrincipalResponse>), ApiError> {
    let prev_session = jar
        .get(SESSION_COOKIE_NAME)
        .map(|c| c.value().to_string());
    let (principal, raw_token) = state
        .runtime
        .invites
        .accept_local_invite_with_prev(
            &code,
            AcceptLocalInviteInput {
                username: body.username,
                email: body.email,
                password: body.password.expose_secret().to_string(),
            },
            ctx.audit_context(),
            prev_session.as_deref(),
        )
        .await?;
    let lifetime_days = state
        .runtime
        .settings
        .get_auth()
        .await
        .map(|a| a.settings.session_lifetime_days)
        .unwrap_or(30);
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_session_cookie(
        raw_token,
        proxy.cookie_path(),
        secure,
        lifetime_days,
    ));
    Ok((StatusCode::CREATED, jar, Json(principal.into())))
}

#[utoipa::path(
    post,
    path = "/auth/invites/{code}/plex/start",
    tag = "Auth",
    params(("code" = String, Path, description = "Shareable invite token")),
    responses(
        (status = 200, description = "Plex PIN created for invite onboarding", body = PlexLoginPinDto),
        (status = 403, description = "Plex sign-up not enabled for this invite", body = ErrorEnvelope),
        (status = 404, description = "Invite not found", body = ErrorEnvelope),
        (status = 409, description = "Invite expired, revoked, or exhausted", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn plex_invite_start(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<PlexLoginPinDto>), ApiError> {
    let res = state.runtime.invites.plex_invite_start(&code).await?;
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let poll_nonce = res.poll_nonce.as_deref().unwrap_or_default();
    let jar = jar.add(build_plex_pin_cookie(
        res.pin_id,
        poll_nonce,
        proxy.cookie_path(),
        secure,
    ));
    Ok((jar, Json(res.into())))
}

#[utoipa::path(
    post,
    path = "/auth/invites/{code}/plex/poll",
    tag = "Auth",
    params(("code" = String, Path, description = "Shareable invite token")),
    request_body = PlexPollBody,
    responses(
        (status = 200, description = "Plex invite poll result", body = PlexLoginPollDto),
        (status = 400, description = "Invalid PIN", body = ErrorEnvelope),
        (status = 401, description = "PIN unknown, expired, or missing cookie", body = ErrorEnvelope),
        (status = 403, description = "PIN mismatch", body = ErrorEnvelope),
        (status = 409, description = "Plex account already registered or invite unavailable", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn plex_invite_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
    Json(body): Json<PlexPollBody>,
) -> Result<(CookieJar, Json<PlexLoginPollDto>), ApiError> {
    if body.pin_id <= 0 {
        return Err(ApiError::BadRequest("Invalid Plex pin_id".to_string()));
    }
    let cookie_raw = jar
        .get(PLEX_PIN_COOKIE_NAME)
        .map(|c| c.value().to_string());
    let Some(poll_nonce) = cookie_raw
        .as_deref()
        .and_then(|v| parse_plex_pin_cookie(v, body.pin_id))
    else {
        state
            .record_security_audit(
                None,
                "auth.login_failed",
                ctx.client_ip_string(),
                ctx.user_agent.clone(),
                serde_json::json!({
                    "provider": "invite",
                    "reason": "pin_cookie_mismatch",
                }),
            )
            .await;
        return Err(ApiError::Unauthorized(
            "Missing or mismatched Plex PIN cookie".to_string(),
        ));
    };
    let prev_session = jar
        .get(SESSION_COOKIE_NAME)
        .map(|c| c.value().to_string());
    let (res, token_opt) = state
        .runtime
        .invites
        .plex_invite_poll_with_prev(
            &code,
            body.pin_id,
            poll_nonce,
            ctx.audit_context(),
            prev_session.as_deref(),
        )
        .await?;
    let jar = if let Some(raw_token) = token_opt {
        let lifetime_days = state
            .runtime
            .settings
            .get_auth()
            .await
            .map(|a| a.settings.session_lifetime_days)
            .unwrap_or(30);
        let proxy = state.proxy.snapshot();
        let secure = cookie_is_secure(&ctx, &proxy);
        jar.add(clear_plex_pin_cookie(proxy.cookie_path(), secure))
            .add(build_session_cookie(
                raw_token,
                proxy.cookie_path(),
                secure,
                lifetime_days,
            ))
    } else {
        jar
    };
    Ok((jar, Json(res.into())))
}

