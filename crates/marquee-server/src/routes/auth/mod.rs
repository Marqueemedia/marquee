//! Authentication HTTP routes: cookie helpers, local setup/login/logout/me, and
//! rate-limited OpenAPI router wiring external providers and self-service/invite flows.

mod account_invites;
mod device;
mod external;

pub use account_invites::{
    AcceptLocalInviteBody, ChangePasswordBody, PublicInvitePreviewResponse, PublicInviteStatusDto,
};
pub use device::{
    DeviceAuthResponse, DeviceCodeApproveBody, DeviceCodePollBody, DeviceCodePollResponse,
    DeviceCodeStartBody, DeviceCodeStartResponse, DeviceLoginBody, DeviceMetaBody,
    DeviceOidcCallbackBody, DeviceOidcStartDto, DevicePairClaimBody, DevicePairQrResponse,
    DevicePlexPollBody, DevicePlexPollDto, DevicePlexStartDto, DeviceRefreshBody,
};
pub use external::{
    AuthProvidersResponse, OidcCallbackBody, OidcStartBody, OidcStartDto, PlexLoginPinDto,
    PlexLoginPollDto, PlexPollBody,
};

pub(super) use std::fmt;
pub(super) use std::sync::Arc;

pub(super) use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    middleware,
};
pub(super) use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
pub(super) use chrono::{DateTime, Utc};
pub(super) use secrecy::{ExposeSecret, SecretString};
pub(super) use serde::{Deserialize, Serialize};
pub(super) use serde_json::Value;
pub(super) use utoipa::ToSchema;
pub(super) use utoipa_axum::{router::OpenApiRouter, routes};

pub(super) use marquee_core::{
    AcceptLocalInviteInput, AuthPrincipal, AuthProvidersSummary, InviteStatus,
    MAX_PREFERENCES_JSON_BYTES, OidcStartResponse, PlexLoginPinResponse, PlexLoginPollResponse,
    PublicInvitePreview, SetupRequest,
};
pub(super) use marquee_domain::UserId;
pub(super) use url::Url;

pub(super) use crate::error::{ApiError, ErrorEnvelope};
pub(super) use crate::middleware::{
    AuthRateLimiter, AuthUser, SESSION_COOKIE_NAME, ServerState, SessionUser, WebSessionUser,
    auth_rate_limit_middleware,
};
pub(super) use crate::proxy::{ProxyConfig, RequestContext};

pub(super) const OIDC_STATE_COOKIE_NAME: &str = "marquee_oidc_state";
pub(super) const PLEX_PIN_COOKIE_NAME: &str = "marquee_plex_pin";
pub(super) const MAX_EMAIL_LEN: usize = 254;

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

#[derive(Debug, Clone, Serialize, ToSchema)]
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


/// Returns `true` when session and auth-flow cookies should carry the `Secure` attribute.
///
/// Sets `Secure` whenever the request arrived over verified HTTPS (`ctx.is_https`) OR when
/// `PUBLIC_URL` is `https://` and this request targets that public origin/host (protecting
/// deployments behind a reverse proxy before `TRUSTED_PROXIES` is configured while allowing
/// direct HTTP LAN access like `http://192.168.x.x:9898` to store host-only cookies).
pub(super) fn cookie_is_secure(ctx: &RequestContext, proxy: &ProxyConfig) -> bool {
    if ctx.is_https {
        return true;
    }
    if let Some(public_origin) = proxy
        .public_origin
        .as_deref()
        .filter(|o| o.starts_with("https://"))
    {
        if ctx
            .request_origin
            .as_deref()
            .is_some_and(|origin| origin.eq_ignore_ascii_case(public_origin))
        {
            return true;
        }
        return ctx
            .effective_host
            .as_deref()
            .and_then(|host| Url::parse(&format!("https://{host}")).ok())
            .map(|u| u.origin().ascii_serialization())
            .is_some_and(|https_origin| https_origin.eq_ignore_ascii_case(public_origin));
    }
    // Mirror csrf_guard_middleware: in zero-config TLS-terminating reverse proxies (neither
    // PUBLIC_URL nor TRUSTED_PROXIES configured), honor an https://<effective_host> Origin so
    // session/OAuth cookies still carry Secure while direct HTTP LAN logins remain non-Secure.
    if proxy.public_origin.is_none()
        && proxy.trusted_proxies.is_empty()
        && let (Some(req_origin), Some(host)) = (
            ctx.request_origin.as_deref(),
            ctx.effective_host.as_deref(),
        )
        && let Ok(expected) = Url::parse(&format!("https://{host}"))
    {
        return req_origin.eq_ignore_ascii_case(&expected.origin().ascii_serialization());
    }
    false
}

pub(super) fn build_session_cookie(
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

pub(super) fn build_oidc_state_cookie(state_val: String, cookie_path: &str, is_https: bool) -> Cookie<'static> {
    Cookie::build((OIDC_STATE_COOKIE_NAME, state_val))
        .path(cookie_path.to_string())
        .max_age(time::Duration::minutes(10))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .into()
}

pub(super) fn clear_oidc_state_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
    let mut c = Cookie::build((OIDC_STATE_COOKIE_NAME, ""))
        .path(cookie_path.to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .build();
    c.make_removal();
    c
}

pub(super) fn build_plex_pin_cookie(
    pin_id: i64,
    poll_nonce: &str,
    cookie_path: &str,
    is_https: bool,
) -> Cookie<'static> {
    Cookie::build((PLEX_PIN_COOKIE_NAME, format!("{pin_id}.{poll_nonce}")))
        .path(cookie_path.to_string())
        .max_age(time::Duration::minutes(10))
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .into()
}

/// Parses a `{pin_id}.{poll_nonce}` cookie and returns the nonce only when `pin_id` matches.
pub(super) fn parse_plex_pin_cookie(raw: &str, expected_pin_id: i64) -> Option<&str> {
    let (id_part, nonce) = raw.split_once('.')?;
    if id_part != expected_pin_id.to_string() || nonce.is_empty() {
        return None;
    }
    Some(nonce)
}

pub(super) fn clear_plex_pin_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
    let mut c = Cookie::build((PLEX_PIN_COOKIE_NAME, ""))
        .path(cookie_path.to_string())
        .http_only(true)
        .same_site(SameSite::Lax)
        .secure(is_https)
        .build();
    c.make_removal();
    c
}

pub(super) fn clear_session_cookie(cookie_path: &str, is_https: bool) -> Cookie<'static> {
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
        .get_auth_public()
        .await
        .map(|a| a.session_lifetime_days)
        .unwrap_or(30);
    let (principal, raw_token) = state
        .runtime
        .auth
        .initial_setup_with_ttl(
            SetupRequest {
                username: body.username,
                email: body.email,
                password: body.password,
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
    let auth_cfg = state.runtime.settings.get_auth_public().await?;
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


pub fn router(
    rate_limiter: Arc<AuthRateLimiter>,
    audit_state: Option<Arc<ServerState>>,
) -> OpenApiRouter<Arc<ServerState>> {
    let limited = OpenApiRouter::new()
        .routes(routes!(setup))
        .routes(routes!(login))
        .routes(routes!(account_invites::change_password))
        .routes(routes!(external::jellyfin_login))
        .routes(routes!(external::plex_start))
        .routes(routes!(external::plex_poll))
        .routes(routes!(external::oidc_start))
        .routes(routes!(external::oidc_callback))
        .routes(routes!(external::forward_auth_login))
        .routes(routes!(account_invites::preview_invite))
        .routes(routes!(account_invites::accept_local_invite))
        .routes(routes!(account_invites::plex_invite_start))
        .routes(routes!(account_invites::plex_invite_poll))
        .routes(routes!(device::device_claim))
        .routes(routes!(device::device_code_start))
        .routes(routes!(device::device_code_poll))
        .routes(routes!(device::device_login))
        .routes(routes!(device::device_jellyfin_login))
        .routes(routes!(device::device_oidc_start))
        .routes(routes!(device::device_oidc_callback))
        .routes(routes!(device::device_plex_start))
        .routes(routes!(device::device_plex_poll))
        .routes(routes!(device::device_refresh))
        .route_layer(middleware::from_fn_with_state(
            (rate_limiter, audit_state),
            auth_rate_limit_middleware,
        ));

    OpenApiRouter::new()
        .routes(routes!(auth_status))
        .routes(routes!(external::auth_providers))
        .routes(routes!(logout))
        .routes(routes!(me))
        .routes(routes!(device::device_pair))
        .routes(routes!(device::device_code_approve))
        .routes(routes!(device::device_logout))
        .routes(routes!(
            account_invites::get_my_preferences,
            account_invites::update_my_preferences
        ))
        .merge(limited)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn ctx_for(proxy: &ProxyConfig, peer: IpAddr, headers: &[(&str, &str)]) -> RequestContext {
        let mut map = HeaderMap::new();
        for (k, v) in headers {
            map.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(v).unwrap(),
            );
        }
        RequestContext::from_headers(proxy, peer, &map)
    }

    #[test]
    fn cookie_is_secure_allows_direct_lan_http_while_protecting_https_public_url() {
        let lan_peer = IpAddr::V4(Ipv4Addr::new(192, 168, 0, 50));
        let docker_gw = IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1));
        let proxy = ProxyConfig::from_env_values_and_general(
            Some("https://marquee.example.com"),
            Some("172.16.0.0/12"),
            None,
            false,
            None,
        );

        // 1. Trusted HTTPS proxy -> Secure.
        let trusted_https = ctx_for(
            &proxy,
            docker_gw,
            &[
                ("host", "marquee.example.com"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-for", "203.0.113.10"),
            ],
        );
        assert!(cookie_is_secure(&trusted_https, &proxy));

        // 2. Direct LAN HTTP (both untrusted peer and Docker NAT gateway with no X-Forwarded-*) -> not Secure.
        let direct_lan_untrusted = ctx_for(
            &proxy,
            lan_peer,
            &[
                ("host", "192.168.0.19:9898"),
                ("origin", "http://192.168.0.19:9898"),
            ],
        );
        assert!(!cookie_is_secure(&direct_lan_untrusted, &proxy));

        let direct_lan_docker = ctx_for(
            &proxy,
            docker_gw,
            &[
                ("host", "192.168.0.19:9898"),
                ("origin", "http://192.168.0.19:9898"),
            ],
        );
        assert!(!cookie_is_secure(&direct_lan_docker, &proxy));

        // 3. Untrusted/misconfigured HTTPS proxy forwarding public Origin -> Secure.
        let untrusted_public_origin = ctx_for(
            &proxy,
            lan_peer,
            &[
                ("host", "192.168.0.19:9898"),
                ("origin", "https://marquee.example.com"),
            ],
        );
        assert!(cookie_is_secure(&untrusted_public_origin, &proxy));

        // 4. Untrusted proxy forwarding public Host (with or without default :443) -> Secure.
        let untrusted_public_host = ctx_for(&proxy, lan_peer, &[("host", "marquee.example.com")]);
        assert!(cookie_is_secure(&untrusted_public_host, &proxy));
        let untrusted_public_host_443 =
            ctx_for(&proxy, lan_peer, &[("host", "marquee.example.com:443")]);
        assert!(cookie_is_secure(&untrusted_public_host_443, &proxy));

        // 5. HTTP PUBLIC_URL or None -> only Secure when ctx.is_https.
        let http_proxy = ProxyConfig::from_env_values_and_general(
            Some("http://192.168.0.19:9898"),
            Some("172.16.0.0/12"),
            None,
            false,
            None,
        );
        assert!(!cookie_is_secure(
            &ctx_for(&http_proxy, lan_peer, &[("host", "192.168.0.19:9898")]),
            &http_proxy
        ));
        let no_public_proxy = ProxyConfig::from_env_values_and_general(
            None,
            Some("172.16.0.0/12"),
            None,
            false,
            None,
        );
        assert!(!cookie_is_secure(
            &ctx_for(&no_public_proxy, lan_peer, &[("host", "192.168.0.19:9898")]),
            &no_public_proxy
        ));

        // 6. Zero-config TLS proxy (no PUBLIC_URL, no TRUSTED_PROXIES) honors https://<host> Origin,
        // while direct HTTP LAN requests remain non-Secure.
        let zero_cfg_proxy = ProxyConfig::default();
        assert!(cookie_is_secure(
            &ctx_for(
                &zero_cfg_proxy,
                lan_peer,
                &[
                    ("host", "marquee.local"),
                    ("origin", "https://marquee.local"),
                ],
            ),
            &zero_cfg_proxy
        ));
        assert!(!cookie_is_secure(
            &ctx_for(
                &zero_cfg_proxy,
                lan_peer,
                &[
                    ("host", "192.168.0.19:9898"),
                    ("origin", "http://192.168.0.19:9898"),
                ],
            ),
            &zero_cfg_proxy
        ));
    }
}
