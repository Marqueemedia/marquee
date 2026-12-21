use std::fmt;
use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    middleware,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::{DateTime, Utc};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AcceptLocalInviteInput, AuthMethod, AuthPrincipal, AuthProvidersSummary, InviteStatus,
    MAX_PREFERENCES_JSON_BYTES, OidcStartResponse, PlexLoginPinResponse, PlexLoginPollResponse,
    PublicInvitePreview, SetupRequest,
};
use marquee_domain::UserId;
use url::Url;

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    AuthRateLimiter, AuthUser, SESSION_COOKIE_NAME, ServerState, SessionUser,
    auth_rate_limit_middleware,
};
use crate::proxy::{ProxyConfig, RequestContext};

const OIDC_STATE_COOKIE_NAME: &str = "marquee_oidc_state";
const PLEX_PIN_COOKIE_NAME: &str = "marquee_plex_pin";
const MAX_EMAIL_LEN: usize = 254;

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthStatusResponse {
    pub initialized: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct SetupBody {
    pub username: String,
    pub email: Option<String>,
    #[schema(value_type = String)]
    pub password: SecretString,
}

impl fmt::Debug for SetupBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetupBody")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize, ToSchema)]
pub struct LoginBody {
    pub username: String,
    #[schema(value_type = String)]
    pub password: SecretString,
}

impl fmt::Debug for LoginBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginBody")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PrincipalResponse {
    pub user_id: UserId,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub permissions: Vec<String>,
    pub read_only_mode: bool,
    pub recycle_bin_path: Option<String>,
}

impl From<AuthPrincipal> for PrincipalResponse {
    fn from(p: AuthPrincipal) -> Self {
        Self {
            user_id: p.user_id,
            username: p.username,
            email: p.email,
            roles: p.roles,
            permissions: p.permissions.into_iter().collect(),
            read_only_mode: false,
            recycle_bin_path: None,
        }
    }
}

fn cookie_is_secure(ctx: &RequestContext, proxy: &ProxyConfig) -> bool {
    ctx.is_https
        || proxy
            .public_origin
            .as_deref()
            .is_some_and(|o| o.starts_with("https://"))
}

fn build_session_cookie(
    token: String,
    cookie_path: &str,
    is_https: bool,
    lifetime_days: i64,
) -> Cookie<'static> {
    let days = lifetime_days.clamp(1, 365);
    Cookie::build((SESSION_COOKIE_NAME, token))
        .path(cookie_path.to_string())
        .max_age(time::Duration::days(days))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .into()
}

fn build_oidc_state_cookie(state_val: String, cookie_path: &str, is_https: bool) -> Cookie<'static> {
    Cookie::build((OIDC_STATE_COOKIE_NAME, state_val))
        .path(cookie_path.to_string())
        .max_age(time::Duration::minutes(10))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .into()
}

fn clear_oidc_state_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
    let mut c = Cookie::build((OIDC_STATE_COOKIE_NAME, ""))
        .path(cookie_path.to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .build();
    c.make_removal();
    c
}

fn build_plex_pin_cookie(pin_id: i64, cookie_path: &str, is_https: bool) -> Cookie<'static> {
    Cookie::build((PLEX_PIN_COOKIE_NAME, pin_id.to_string()))
        .path(cookie_path.to_string())
        .max_age(time::Duration::minutes(10))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .into()
}

fn clear_plex_pin_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
    let mut c = Cookie::build((PLEX_PIN_COOKIE_NAME, ""))
        .path(cookie_path.to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .build();
    c.make_removal();
    c
}

fn clear_session_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
    let mut c = Cookie::build((SESSION_COOKIE_NAME, ""))
        .path(cookie_path.to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .build();
    c.make_removal();
    c
}

#[utoipa::path(
    get,
    path = "/auth/status",
    tag = "Auth",
    responses(
        (status = 200, description = "Initialization status", body = AuthStatusResponse)
    )
)]
async fn auth_status(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<AuthStatusResponse>, ApiError> {
    let initialized = state.runtime.auth.is_initialized().await?;
    Ok(Json(AuthStatusResponse { initialized }))
}

#[utoipa::path(
    post,
    path = "/auth/setup",
    tag = "Auth",
    request_body = SetupBody,
    responses(
        (status = 201, description = "First admin created and signed in", body = PrincipalResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 409, description = "Already initialized", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
async fn setup(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<SetupBody>,
) -> Result<(StatusCode, CookieJar, Json<PrincipalResponse>), ApiError> {
    if let Some(ref email) = body.email
        && email.trim().len() > MAX_EMAIL_LEN
    {
        return Err(ApiError::BadRequest(format!(
            "Email must not exceed {MAX_EMAIL_LEN} characters"
        )));
    }

    let lifetime_days = state
        .runtime
        .settings
        .get_auth()
        .await
        .map(|a| a.settings.session_lifetime_days)
        .unwrap_or(30);
    let (principal, raw_token) = state
        .runtime
        .auth
        .initial_setup_with_ttl(
            SetupRequest {
                username: body.username,
                email: body.email,
                password: body.password.expose_secret().to_string(),
            },
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
            Some(lifetime_days),
        )
        .await?;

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
    path = "/auth/login",
    tag = "Auth",
    request_body = LoginBody,
    responses(
        (status = 200, description = "Authenticated session created", body = PrincipalResponse),
        (status = 401, description = "Invalid credentials", body = ErrorEnvelope),
        (status = 403, description = "Local authentication is disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
async fn login(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<LoginBody>,
) -> Result<(CookieJar, Json<PrincipalResponse>), ApiError> {
    let auth_cfg = state.runtime.settings.get_auth().await?.settings;
    if !auth_cfg.local_auth_enabled {
        return Err(ApiError::Forbidden(
            "Local authentication is disabled".to_string(),
        ));
    }
    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (principal, raw_token) = state
        .runtime
        .auth
        .login_local_with_options(
            &body.username,
            body.password.expose_secret(),
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
            Some(auth_cfg.session_lifetime_days),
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

#[utoipa::path(
    post,
    path = "/auth/logout",
    tag = "Auth",
    responses(
        (status = 204, description = "Logged out")
    )
)]
async fn logout(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
) -> Result<(StatusCode, CookieJar), ApiError> {
    if let Some(cookie) = jar.get(SESSION_COOKIE_NAME) {
        state
            .runtime
            .auth
            .logout_with_audit(cookie.value(), ctx.audit_context())
            .await?;
    }
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    Ok((
        StatusCode::NO_CONTENT,
        jar.add(clear_session_cookie(proxy.cookie_path(), secure)),
    ))
}

#[utoipa::path(
    get,
    path = "/auth/me",
    tag = "Auth",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Current authenticated principal", body = PrincipalResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope)
    )
)]
async fn me(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Json<PrincipalResponse> {
    let can_see_recycle_bin_path = principal.has_permission("library.delete")
        || principal.has_permission("system.settings");
    let mut resp: PrincipalResponse = principal.into();
    if let Ok(cfg) = state.runtime.importer.get_media_management_config().await {
        resp.read_only_mode = cfg.read_only_mode;
        if can_see_recycle_bin_path {
            resp.recycle_bin_path = cfg.recycle_bin_path;
        }
    }
    Json(resp)
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthProvidersResponse {
    pub local_enabled: bool,
    pub oidc_enabled: bool,
    pub oidc_display_name: Option<String>,
    pub plex_enabled: bool,
    pub jellyfin_enabled: bool,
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

#[derive(Debug, Deserialize, ToSchema)]
pub struct OidcCallbackBody {
    pub state: String,
    pub code: String,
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
async fn auth_providers(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<AuthProvidersResponse>, ApiError> {
    let summary = state.runtime.external_auth.list_providers().await?;
    Ok(Json(summary.into()))
}

#[utoipa::path(
    get,
    path = "/auth/me/preferences",
    tag = "Auth",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Current user UI preferences", body = Value))
)]
async fn get_my_preferences(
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
async fn update_my_preferences(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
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
async fn oidc_start(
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
async fn oidc_callback(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<OidcCallbackBody>,
) -> Result<(CookieJar, Json<PrincipalResponse>), ApiError> {
    if body.state.trim().is_empty() || body.code.trim().is_empty() {
        return Err(ApiError::BadRequest(
            "OIDC callback requires non-empty state and code".to_string(),
        ));
    }
    let cookie_state = jar
        .get(OIDC_STATE_COOKIE_NAME)
        .map(|c| c.value().to_string());
    if cookie_state.as_deref() != Some(body.state.as_str()) {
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
            &body.code,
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
async fn plex_start(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<PlexLoginPinDto>), ApiError> {
    let pin = state.runtime.external_auth.plex_start().await?;
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_plex_pin_cookie(
        pin.pin_id,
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
async fn plex_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    jar: CookieJar,
    Json(body): Json<PlexPollBody>,
) -> Result<(CookieJar, Json<PlexLoginPollDto>), ApiError> {
    if body.pin_id <= 0 {
        return Err(ApiError::BadRequest("Invalid Plex pin_id".to_string()));
    }
    let expected_pin = body.pin_id.to_string();
    let cookie_pin = jar
        .get(PLEX_PIN_COOKIE_NAME)
        .map(|c| c.value().to_string());
    if cookie_pin.as_deref() != Some(expected_pin.as_str()) {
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
    }
    let prev_session = jar.get(SESSION_COOKIE_NAME).map(|c| c.value().to_string());
    let (res, token_opt) = state
        .runtime
        .external_auth
        .plex_poll_with_prev(
            body.pin_id,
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
async fn jellyfin_login(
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
            body.password.expose_secret(),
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
async fn forward_auth_login(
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
    let auth_cfg = state.runtime.settings.get_auth().await?.settings;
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
async fn change_password(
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
async fn preview_invite(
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
async fn accept_local_invite(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
    Json(body): Json<AcceptLocalInviteBody>,
) -> Result<(StatusCode, CookieJar, Json<PrincipalResponse>), ApiError> {
    let (principal, raw_token) = state
        .runtime
        .invites
        .accept_local_invite(
            &code,
            AcceptLocalInviteInput {
                username: body.username,
                email: body.email,
                password: body.password.expose_secret().to_string(),
            },
            ctx.audit_context(),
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
async fn plex_invite_start(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
) -> Result<(CookieJar, Json<PlexLoginPinDto>), ApiError> {
    let res = state.runtime.invites.plex_invite_start(&code).await?;
    let proxy = state.proxy.snapshot();
    let secure = cookie_is_secure(&ctx, &proxy);
    let jar = jar.add(build_plex_pin_cookie(
        res.pin_id,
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
async fn plex_invite_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    Path(code): Path<String>,
    jar: CookieJar,
    Json(body): Json<PlexPollBody>,
) -> Result<(CookieJar, Json<PlexLoginPollDto>), ApiError> {
    if body.pin_id <= 0 {
        return Err(ApiError::BadRequest("Invalid Plex pin_id".to_string()));
    }
    let expected_pin = body.pin_id.to_string();
    let cookie_pin = jar
        .get(PLEX_PIN_COOKIE_NAME)
        .map(|c| c.value().to_string());
    if cookie_pin.as_deref() != Some(expected_pin.as_str()) {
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
    }
    let (res, token_opt) = state
        .runtime
        .invites
        .plex_invite_poll(&code, body.pin_id, ctx.audit_context())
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

pub fn router(
    rate_limiter: Arc<AuthRateLimiter>,
    audit_state: Option<Arc<ServerState>>,
) -> OpenApiRouter<Arc<ServerState>> {
    let limited = OpenApiRouter::new()
        .routes(routes!(setup))
        .routes(routes!(login))
        .routes(routes!(change_password))
        .routes(routes!(jellyfin_login))
        .routes(routes!(plex_start))
        .routes(routes!(plex_poll))
        .routes(routes!(oidc_start))
        .routes(routes!(oidc_callback))
        .routes(routes!(forward_auth_login))
        .routes(routes!(preview_invite))
        .routes(routes!(accept_local_invite))
        .routes(routes!(plex_invite_start))
        .routes(routes!(plex_invite_poll))
        .route_layer(middleware::from_fn_with_state(
            (rate_limiter, audit_state),
            auth_rate_limit_middleware,
        ));

    OpenApiRouter::new()
        .routes(routes!(auth_status))
        .routes(routes!(auth_providers))
        .routes(routes!(logout))
        .routes(routes!(me))
        .routes(routes!(get_my_preferences, update_my_preferences))
        .merge(limited)
}
