//! External identity provider authentication routes (OIDC, Plex PIN, Jellyfin, Forward-Auth).

use super::*;

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthProvidersResponse {
    pub local_enabled: bool,
    pub oidc_enabled: bool,
    pub oidc_display_name: Option<String>,
    pub plex_enabled: bool,
    pub jellyfin_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jellyfin_server_type: Option<String>,
    pub forward_auth_enabled: bool,
}

impl From<AuthProvidersSummary> for AuthProvidersResponse {
    fn from(s: AuthProvidersSummary) -> Self {
        Self {
            local_enabled: s.local_enabled,
            oidc_enabled: s.oidc_enabled,
            oidc_display_name: s.oidc_display_name,
            plex_enabled: s.plex_enabled,
            jellyfin_enabled: s.jellyfin_enabled,
            jellyfin_server_type: s.jellyfin_server_type,
            forward_auth_enabled: s.forward_auth_enabled,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct OidcStartBody {
    pub redirect_uri: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct OidcStartDto {
    pub authorize_url: String,
    pub state: String,
}

impl From<OidcStartResponse> for OidcStartDto {
    fn from(r: OidcStartResponse) -> Self {
        Self {
            authorize_url: r.authorize_url,
            state: r.state,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct OidcCallbackBody {
    pub state: String,
    #[schema(value_type = String)]
    pub code: SecretString,
}

impl std::fmt::Debug for OidcCallbackBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcCallbackBody")
            .field("state", &"[REDACTED]")
            .field("code", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexLoginPinDto {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
}

impl From<PlexLoginPinResponse> for PlexLoginPinDto {
    fn from(r: PlexLoginPinResponse) -> Self {
        Self {
            pin_id: r.pin_id,
            code: r.code,
            auth_url: r.auth_url,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PlexPollBody {
    pub pin_id: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PlexLoginPollDto {
    pub authorized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub principal: Option<PrincipalResponse>,
}

impl From<PlexLoginPollResponse> for PlexLoginPollDto {
    fn from(r: PlexLoginPollResponse) -> Self {
        Self {
            authorized: r.authorized,
            principal: r.principal.map(Into::into),
        }
    }
}


#[utoipa::path(
    get,
    path = "/auth/providers",
    tag = "Auth",
    responses((status = 200, description = "Enabled authentication providers", body = AuthProvidersResponse))
)]
pub(super) async fn auth_providers(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<AuthProvidersResponse>, ApiError> {
    let summary = state.runtime.external_auth.list_providers().await?;
    Ok(Json(summary.into()))
}


#[utoipa::path(
    post,
    path = "/auth/oidc/start",
    tag = "Auth",
    request_body = OidcStartBody,
    responses(
        (status = 200, description = "OIDC PKCE authorization URL", body = OidcStartDto),
        (status = 400, description = "Invalid redirect_uri", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn oidc_start(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<OidcStartBody>,
) -> Result<(CookieJar, Json<OidcStartDto>), ApiError> {
    let trimmed_redirect = body.redirect_uri.trim();
    let parsed_redirect = Url::parse(trimmed_redirect)
        .map_err(|_| ApiError::BadRequest("Invalid OIDC redirect_uri".to_string()))?;
    if !matches!(parsed_redirect.scheme(), "http" | "https")
        || !parsed_redirect.username().is_empty()
        || parsed_redirect.password().is_some()
        || parsed_redirect.query().is_some()
        || parsed_redirect.fragment().is_some()
    {
        return Err(ApiError::BadRequest(
            "OIDC redirect_uri must be a clean http or https URL without credentials, query string, or fragments"
                .to_string(),
        ));
    }
    let proxy = state.proxy.snapshot();
    let expected_path = format!(
        "{}/auth/oidc/callback",
        proxy.mounted_base_path.trim_end_matches('/')
    );
    if parsed_redirect.path() != expected_path {
        return Err(ApiError::BadRequest(format!(
            "OIDC redirect_uri path must match '{expected_path}'"
        )));
    }
    let redirect_origin = parsed_redirect.origin().ascii_serialization();
    if redirect_origin == "null" {
        return Err(ApiError::BadRequest(
            "OIDC redirect_uri must have a valid origin".to_string(),
        ));
    }
    let expected = proxy
        .public_origin
        .as_deref()
        .map(str::to_string)
        .or_else(|| ctx.effective_origin())
        .ok_or_else(|| {
            ApiError::BadRequest(
                "Cannot validate OIDC redirect_uri origin without Host header or PUBLIC_URL"
                    .to_string(),
            )
        })?;
    let matches_https_upgrade = proxy.public_origin.is_none()
        && proxy.trusted_proxies.is_empty()
        && expected
            .strip_prefix("http://")
            .is_some_and(|rest| redirect_origin.eq_ignore_ascii_case(&format!("https://{rest}")));
    if !redirect_origin.eq_ignore_ascii_case(&expected) && !matches_https_upgrade {
        return Err(ApiError::BadRequest(
            "OIDC redirect_uri origin does not match server origin".to_string(),
        ));
    }

    let res = state
        .runtime
        .external_auth
        .oidc_start(trimmed_redirect)
        .await?;
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_oidc_state_cookie(
        res.state.clone(),
        proxy.cookie_path(),
        secure,
    ));
    Ok((jar, Json(res.into())))
}

#[utoipa::path(
    post,
    path = "/auth/oidc/callback",
    tag = "Auth",
    request_body = OidcCallbackBody,
    responses(
        (status = 200, description = "OIDC login completed", body = PrincipalResponse),
        (status = 400, description = "Missing state or code", body = ErrorEnvelope),
        (status = 401, description = "Invalid or expired OIDC state", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn oidc_callback(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<OidcCallbackBody>,
) -> Result<(CookieJar, Json<PrincipalResponse>), ApiError> {
    if body.state.trim().is_empty() || body.code.expose_secret().trim().is_empty() {
        return Err(ApiError::BadRequest(
            "OIDC callback requires non-empty state and code".to_string(),
        ));
    }
    let cookie_state = jar
        .get(OIDC_STATE_COOKIE_NAME)
        .map(|c| c.value().to_string());
    let state_matches = {
        use subtle::ConstantTimeEq;
        cookie_state
            .as_deref()
            .is_some_and(|cs| bool::from(cs.as_bytes().ct_eq(body.state.as_bytes())))
    };
    if !state_matches {
        state
            .record_security_audit(
                None,
                "auth.login_failed",
                ctx.client_ip_string(),
                ctx.user_agent.clone(),
                serde_json::json!({
                    "provider": "oidc",
                    "reason": "state_cookie_mismatch",
                }),
            )
            .await;
        return Err(ApiError::Unauthorized(
            "Missing or mismatched OIDC state cookie".to_string(),
        ));
    }
    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (principal, raw_token) = state
        .runtime
        .external_auth
        .oidc_callback_with_prev(
            &body.state,
            body.code.expose_secret(),
            ctx.audit_context(),
            prev_session.as_deref(),
        )
        .await?;
    let lifetime_days = state
        .runtime
        .settings
        .get_auth_public()
        .await
        .map(|a| a.session_lifetime_days)
        .unwrap_or(30);
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar
        .add(clear_oidc_state_cookie(proxy.cookie_path(), secure))
        .add(build_session_cookie(
            raw_token,
            proxy.cookie_path(),
            secure,
            lifetime_days,
        ));
    Ok((jar, Json(principal.into())))
}

#[utoipa::path(
    post,
    path = "/auth/plex/start",
    tag = "Auth",
    responses((status = 200, description = "Plex login PIN created", body = PlexLoginPinDto))
)]
pub(super) async fn plex_start(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<PlexLoginPinDto>), ApiError> {
    let pin = state.runtime.external_auth.plex_start().await?;
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let poll_nonce = pin.poll_nonce.as_deref().unwrap_or_default();
    let jar = jar.add(build_plex_pin_cookie(
        pin.pin_id,
        poll_nonce,
        proxy.cookie_path(),
        secure,
    ));
    Ok((jar, Json(pin.into())))
}

#[utoipa::path(
    post,
    path = "/auth/plex/poll",
    tag = "Auth",
    request_body = PlexPollBody,
    responses(
        (status = 200, description = "Plex PIN authorization status", body = PlexLoginPollDto),
        (status = 401, description = "Missing or mismatched Plex PIN cookie", body = ErrorEnvelope)
    )
)]
pub(super) async fn plex_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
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
                    "provider": "plex",
                    "reason": "pin_cookie_mismatch",
                }),
            )
            .await;
        return Err(ApiError::Unauthorized(
            "Missing or mismatched Plex PIN cookie".to_string(),
        ));
    };
    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (res, token_opt) = state
        .runtime
        .external_auth
        .plex_poll_with_prev(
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
            .get_auth_public()
            .await
            .map(|a| a.session_lifetime_days)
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

#[utoipa::path(
    post,
    path = "/auth/jellyfin/login",
    tag = "Auth",
    request_body = LoginBody,
    responses(
        (status = 200, description = "Jellyfin login succeeded", body = PrincipalResponse),
        (status = 401, description = "Invalid credentials", body = ErrorEnvelope)
    )
)]
pub(super) async fn jellyfin_login(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<LoginBody>,
) -> Result<(CookieJar, Json<PrincipalResponse>), ApiError> {
    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (principal, raw_token) = state
        .runtime
        .external_auth
        .jellyfin_login_with_prev(
            &body.username,
            &body.password,
            ctx.audit_context(),
            prev_session.as_deref(),
        )
        .await?;
    let lifetime_days = state
        .runtime
        .settings
        .get_auth_public()
        .await
        .map(|a| a.session_lifetime_days)
        .unwrap_or(30);
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_session_cookie(
        raw_token,
        proxy.cookie_path(),
        secure,
        lifetime_days,
    ));
    Ok((jar, Json(principal.into())))
}

#[utoipa::path(
    post,
    path = "/auth/forward",
    tag = "Auth",
    responses(
        (status = 200, description = "Forward-Auth session established", body = PrincipalResponse),
        (status = 401, description = "Missing Forward-Auth user header", body = ErrorEnvelope),
        (status = 403, description = "Untrusted proxy or Forward-Auth disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn forward_auth_login(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
    jar: CookieJar,
) -> Result<(CookieJar, Json<PrincipalResponse>), ApiError> {
    if !ctx.is_trusted_proxy {
        return Err(ApiError::Forbidden(
            "Forward-Auth headers are only accepted from trusted proxies".to_string(),
        ));
    }
    let auth_cfg = state.runtime.settings.get_auth_public().await?;
    let cfg = auth_cfg.forward_auth;
    if !cfg.enabled {
        return Err(ApiError::Forbidden(
            "Forward-Auth is disabled".to_string(),
        ));
    }
    let extracted = crate::middleware::extract_forward_auth_headers(&headers, &cfg)
        .map_err(|msg| ApiError::Unauthorized(msg.to_string()))?;

    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (principal, raw_token) = state
        .runtime
        .external_auth
        .authenticate_forward_auth_with_prev(
            &extracted.user,
            extracted.email.as_deref(),
            &extracted.groups,
            ctx.audit_context(),
            prev_session.as_deref(),
        )
        .await?;
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_session_cookie(
        raw_token,
        proxy.cookie_path(),
        secure,
        auth_cfg.session_lifetime_days,
    ));
    Ok((jar, Json(principal.into())))
}

#[cfg(test)]
mod debug_redaction_tests {
    use super::*;
    use crate::routes::dashboard::CalendarIcsQueryParams;
    use crate::routes::requests::{InviteStatusDto, UserInviteResponse};
    use chrono::Utc;
    use marquee_domain::{QuotaOverrideSpec, RoleId, UserInviteId};

    #[test]
    fn server_secret_dtos_redact_secrets_in_debug() {
        let oidc = format!(
            "{:?}",
            OidcCallbackBody {
                state: "st-1".to_string(),
                code: SecretString::from("SUPER_SECRET_OIDC_CODE".to_string()),
            }
        );
        assert!(!oidc.contains("st-1"));
        assert!(!oidc.contains("SUPER_SECRET_OIDC_CODE"));
        assert!(oidc.contains("[REDACTED]"));

        let cal = format!(
            "{:?}",
            CalendarIcsQueryParams {
                start: None,
                end: None,
                include_unmonitored: false,
                token: Some("SUPER_SECRET_ICS_TOKEN".to_string()),
            }
        );
        assert!(!cal.contains("SUPER_SECRET_ICS_TOKEN"));
        assert!(cal.contains("[REDACTED]"));

        let invite = format!(
            "{:?}",
            UserInviteResponse {
                id: UserInviteId::new(1),
                code: Some("SUPER_SECRET_INVITE_CODE".to_string()),
                label: Some("VIP".to_string()),
                role_id: RoleId::new(2),
                role_name: "Requester".to_string(),
                allow_local: true,
                allow_plex: false,
                profile_overrides: vec![],
                quota_override: QuotaOverrideSpec::default(),
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
                max_uses: Some(1),
                uses_count: 0,
                expires_at: None,
                revoked_at: None,
                status: InviteStatusDto::Active,
                created_by_user_id: None,
                created_by_username: None,
                created_at: Utc::now(),
                target_plex_id: None,
                target_plex_username: None,
                target_plex_email: None,
            }
        );
        assert!(!invite.contains("SUPER_SECRET_INVITE_CODE"));
        assert!(invite.contains("[REDACTED]"));
    }
}

