//! Native mobile device session onboarding, pairing, rotation, and logout HTTP routes
//! (`/auth/device/*`).
//!
//! Delegates token lifecycle and pairing state machines to `marquee-core::{auth, external_auth}`.
//! Does *not* issue browser cookies (`routes::auth`) or handle API keys (`routes::security`).
//! Invariants: `mqd_` access tokens and `mqr_` refresh tokens are redacted in `Debug`; OIDC mobile
//! handoff binds strictly to `marquee://auth/oidc/callback` + `handshake_nonce`; public routes
//! sit behind `auth_rate_limit_middleware`.

use super::*;
use crate::extractors::JsonObject;
use marquee_core::{
    DeviceCodePollOutcome, DeviceCodeResult, DeviceOidcStartResponse, DevicePlexPollResponse,
    DevicePlexStartResponse, DeviceSessionMeta, DeviceSessionTokens, PairingQrResult,
};

#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct DeviceMetaBody {
    /// Target mobile OS (`ios` or `android`).
    pub platform: String,
    pub device_name: String,
    pub device_model: Option<String>,
    pub app_version: Option<String>,
}

impl From<DeviceMetaBody> for DeviceSessionMeta {
    fn from(b: DeviceMetaBody) -> Self {
        Self {
            platform: b.platform,
            device_name: b.device_name,
            device_model: b.device_model,
            app_version: b.app_version,
        }
    }
}

#[derive(Clone, Serialize, ToSchema)]
pub struct DeviceAuthResponse {
    pub session_id: marquee_domain::SessionId,
    pub access_token: String,
    pub refresh_token: String,
    pub access_expires_at: DateTime<Utc>,
    pub refresh_expires_at: DateTime<Utc>,
    pub principal: PrincipalResponse,
}

impl DeviceAuthResponse {
    fn from_pair(principal: AuthPrincipal, tokens: DeviceSessionTokens) -> Self {
        Self {
            session_id: tokens.session_id,
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            access_expires_at: tokens.access_expires_at,
            refresh_expires_at: tokens.refresh_expires_at,
            principal: principal.into(),
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct DevicePairQrResponse {
    pub code: String,
    pub qr_payload: String,
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for DevicePairQrResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePairQrResponse")
            .field("code", &"[REDACTED]")
            .field("qr_payload", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl From<PairingQrResult> for DevicePairQrResponse {
    fn from(r: PairingQrResult) -> Self {
        Self {
            code: r.code,
            qr_payload: r.qr_payload,
            expires_at: r.expires_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DevicePairClaimBody {
    #[schema(value_type = String)]
    pub code: SecretString,
    #[serde(flatten)]
    pub device: DeviceMetaBody,
}

impl fmt::Debug for DevicePairClaimBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePairClaimBody")
            .field("code", &"[REDACTED]")
            .field("device", &self.device)
            .finish()
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeviceCodeStartBody {
    #[serde(flatten)]
    pub device: DeviceMetaBody,
}

#[derive(Serialize, ToSchema)]
pub struct DeviceCodeStartResponse {
    pub device_code_secret: String,
    pub user_code: String,
    pub expires_at: DateTime<Utc>,
    pub poll_interval_secs: u32,
}

impl From<DeviceCodeResult> for DeviceCodeStartResponse {
    fn from(r: DeviceCodeResult) -> Self {
        Self {
            device_code_secret: r.device_code_secret,
            user_code: r.user_code,
            expires_at: r.expires_at,
            poll_interval_secs: r.poll_interval_secs,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DeviceCodeApproveBody {
    pub user_code: String,
    #[serde(default = "default_true")]
    pub approve: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize, ToSchema)]
pub struct DeviceCodePollBody {
    #[schema(value_type = String)]
    pub device_code_secret: SecretString,
}

impl fmt::Debug for DeviceCodePollBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCodePollBody")
            .field("device_code_secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct DeviceCodePollResponse {
    /// One of `pending`, `approved`, `expired`, or `denied`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<DeviceAuthResponse>,
}

impl From<DeviceCodePollOutcome> for DeviceCodePollResponse {
    fn from(o: DeviceCodePollOutcome) -> Self {
        let auth = match (o.principal, o.tokens) {
            (Some(p), Some(t)) => Some(DeviceAuthResponse::from_pair(p, t)),
            _ => None,
        };
        Self {
            status: o.status,
            auth,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DeviceLoginBody {
    pub username: String,
    #[schema(value_type = String)]
    pub password: SecretString,
    #[serde(flatten)]
    pub device: DeviceMetaBody,
}

impl fmt::Debug for DeviceLoginBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceLoginBody")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .field("device", &self.device)
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct DeviceOidcStartDto {
    pub authorize_url: String,
    pub state: String,
    pub handshake_nonce: String,
}

impl From<DeviceOidcStartResponse> for DeviceOidcStartDto {
    fn from(r: DeviceOidcStartResponse) -> Self {
        Self {
            authorize_url: r.authorize_url,
            state: r.state,
            handshake_nonce: r.handshake_nonce,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DeviceOidcCallbackBody {
    pub state: String,
    #[schema(value_type = String)]
    pub handshake_nonce: SecretString,
    #[schema(value_type = String)]
    pub code: SecretString,
    #[serde(flatten)]
    pub device: DeviceMetaBody,
}

impl fmt::Debug for DeviceOidcCallbackBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceOidcCallbackBody")
            .field("state", &"[REDACTED]")
            .field("handshake_nonce", &"[REDACTED]")
            .field("code", &"[REDACTED]")
            .field("device", &self.device)
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct DevicePlexStartDto {
    pub pin_id: i64,
    pub code: String,
    pub auth_url: String,
    pub poll_nonce: String,
}

impl From<DevicePlexStartResponse> for DevicePlexStartDto {
    fn from(r: DevicePlexStartResponse) -> Self {
        Self {
            pin_id: r.pin_id,
            code: r.code,
            auth_url: r.auth_url,
            poll_nonce: r.poll_nonce,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DevicePlexPollBody {
    pub pin_id: i64,
    #[schema(value_type = String)]
    pub poll_nonce: SecretString,
    #[serde(flatten)]
    pub device: DeviceMetaBody,
}

impl fmt::Debug for DevicePlexPollBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DevicePlexPollBody")
            .field("pin_id", &self.pin_id)
            .field("poll_nonce", &"[REDACTED]")
            .field("device", &self.device)
            .finish()
    }
}

#[derive(Serialize, ToSchema)]
pub struct DevicePlexPollDto {
    pub authorized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<DeviceAuthResponse>,
}

impl From<DevicePlexPollResponse> for DevicePlexPollDto {
    fn from(r: DevicePlexPollResponse) -> Self {
        let auth = match (r.principal, r.tokens) {
            (Some(p), Some(t)) => Some(DeviceAuthResponse::from_pair(p, t)),
            _ => None,
        };
        Self {
            authorized: r.authorized,
            auth,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct DeviceRefreshBody {
    #[schema(value_type = String)]
    pub refresh_token: SecretString,
    pub app_version: Option<String>,
}

impl fmt::Debug for DeviceRefreshBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceRefreshBody")
            .field("refresh_token", &"[REDACTED]")
            .field("app_version", &self.app_version)
            .finish()
    }
}

fn effective_public_base_url(proxy: &ProxyConfig, ctx: &RequestContext) -> Option<String> {
    let base_path = proxy.mounted_base_path.trim_end_matches('/');
    let origin = proxy
        .public_origin
        .clone()
        .or_else(|| ctx.effective_origin())?;
    Some(format!("{origin}{base_path}"))
}

#[utoipa::path(
    post,
    path = "/auth/device/pair",
    tag = "Auth",
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Single-use QR pairing code created", body = DevicePairQrResponse),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 429, description = "Too many active pairing codes", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_pair(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
) -> Result<(StatusCode, Json<DevicePairQrResponse>), ApiError> {
    state
        .check_interactive_rate_limit("device_pair", principal.user_id)
        .await?;
    let proxy = state.proxy.snapshot();
    let base_url = effective_public_base_url(&proxy, &ctx);
    let instance_id = state.runtime.config_store.get_instance_id().await?;
    let res = state
        .runtime
        .auth
        .create_web_qr_pairing(
            principal.user_id,
            base_url.as_deref(),
            &instance_id,
            ctx.audit_context(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(res.into())))
}

#[utoipa::path(
    post,
    path = "/auth/device/claim",
    tag = "Auth",
    request_body = DevicePairClaimBody,
    responses(
        (status = 200, description = "Pairing code claimed; device session issued", body = DeviceAuthResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Invalid or expired pairing code", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_claim(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DevicePairClaimBody>,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let (principal, tokens) = state
        .runtime
        .auth
        .claim_web_qr_pairing(
            body.code.expose_secret(),
            body.device.into(),
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
        )
        .await?;
    Ok(Json(DeviceAuthResponse::from_pair(principal, tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/device/code",
    tag = "Auth",
    request_body = DeviceCodeStartBody,
    responses(
        (status = 201, description = "Device-initiated pairing code created", body = DeviceCodeStartResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_code_start(
    State(state): State<Arc<ServerState>>,
    JsonObject(body): JsonObject<DeviceCodeStartBody>,
) -> Result<(StatusCode, Json<DeviceCodeStartResponse>), ApiError> {
    let res = state
        .runtime
        .auth
        .start_device_code_pairing(body.device.into())
        .await?;
    Ok((StatusCode::CREATED, Json(res.into())))
}

#[utoipa::path(
    post,
    path = "/auth/device/approve",
    tag = "Auth",
    request_body = DeviceCodeApproveBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Device pairing code approved or denied"),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope),
        (status = 404, description = "Device code not found", body = ErrorEnvelope),
        (status = 409, description = "Device code expired or already handled", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_code_approve(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
    JsonObject(body): JsonObject<DeviceCodeApproveBody>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("device_approve", principal.user_id)
        .await?;
    state
        .runtime
        .auth
        .approve_device_code_pairing(
            principal.user_id,
            &body.user_code,
            body.approve,
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/auth/device/poll",
    tag = "Auth",
    request_body = DeviceCodePollBody,
    responses(
        (status = 200, description = "Device pairing poll status", body = DeviceCodePollResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_code_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DeviceCodePollBody>,
) -> Result<Json<DeviceCodePollResponse>, ApiError> {
    let outcome = state
        .runtime
        .auth
        .poll_device_code_pairing(
            body.device_code_secret.expose_secret(),
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
        )
        .await?;
    Ok(Json(outcome.into()))
}

#[utoipa::path(
    post,
    path = "/auth/device/login",
    tag = "Auth",
    request_body = DeviceLoginBody,
    responses(
        (status = 200, description = "Authenticated device session created", body = DeviceAuthResponse),
        (status = 401, description = "Invalid credentials", body = ErrorEnvelope),
        (status = 403, description = "Local authentication is disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_login(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DeviceLoginBody>,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let auth_cfg = state.runtime.settings.get_auth_public().await?;
    if !auth_cfg.local_auth_enabled {
        return Err(ApiError::Forbidden(
            "Local authentication is disabled".to_string(),
        ));
    }
    let (principal, tokens) = state
        .runtime
        .auth
        .login_local_device(
            &body.username,
            body.password.expose_secret(),
            body.device.into(),
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
        )
        .await?;
    Ok(Json(DeviceAuthResponse::from_pair(principal, tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/device/jellyfin/login",
    tag = "Auth",
    request_body = DeviceLoginBody,
    responses(
        (status = 200, description = "Authenticated device session created via Jellyfin/Emby", body = DeviceAuthResponse),
        (status = 401, description = "Invalid credentials", body = ErrorEnvelope),
        (status = 403, description = "Jellyfin authentication is disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_jellyfin_login(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DeviceLoginBody>,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let (principal, tokens) = state
        .runtime
        .external_auth
        .jellyfin_login_device(
            &body.username,
            &body.password,
            body.device.into(),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(DeviceAuthResponse::from_pair(principal, tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/device/oidc/start",
    tag = "Auth",
    responses(
        (status = 200, description = "Mobile OIDC PKCE authorization URL", body = DeviceOidcStartDto),
        (status = 403, description = "OIDC disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_oidc_start(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<DeviceOidcStartDto>, ApiError> {
    let res = state.runtime.external_auth.oidc_start_device().await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/auth/device/oidc/callback",
    tag = "Auth",
    request_body = DeviceOidcCallbackBody,
    responses(
        (status = 200, description = "Mobile OIDC login completed", body = DeviceAuthResponse),
        (status = 401, description = "Invalid or expired OIDC handshake", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_oidc_callback(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DeviceOidcCallbackBody>,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let (principal, tokens) = state
        .runtime
        .external_auth
        .oidc_callback_device(
            &body.state,
            body.handshake_nonce.expose_secret(),
            body.code.expose_secret(),
            body.device.into(),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(DeviceAuthResponse::from_pair(principal, tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/device/plex/start",
    tag = "Auth",
    responses(
        (status = 200, description = "Mobile Plex PIN created", body = DevicePlexStartDto),
        (status = 403, description = "Plex auth disabled", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_plex_start(
    State(state): State<Arc<ServerState>>,
) -> Result<Json<DevicePlexStartDto>, ApiError> {
    let res = state.runtime.external_auth.plex_start_device().await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/auth/device/plex/poll",
    tag = "Auth",
    request_body = DevicePlexPollBody,
    responses(
        (status = 200, description = "Mobile Plex PIN poll result", body = DevicePlexPollDto),
        (status = 401, description = "Invalid or expired PIN/nonce", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_plex_poll(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DevicePlexPollBody>,
) -> Result<Json<DevicePlexPollDto>, ApiError> {
    if body.pin_id <= 0 {
        return Err(ApiError::validation("pin_id", "Invalid Plex PIN id"));
    }
    let res = state
        .runtime
        .external_auth
        .plex_poll_device(
            body.pin_id,
            body.poll_nonce.expose_secret(),
            body.device.into(),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/auth/device/refresh",
    tag = "Auth",
    request_body = DeviceRefreshBody,
    responses(
        (status = 200, description = "Rotated device session tokens", body = DeviceAuthResponse),
        (status = 401, description = "Invalid, expired, or replayed refresh token", body = ErrorEnvelope),
        (status = 429, description = "Rate limited", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_refresh(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    JsonObject(body): JsonObject<DeviceRefreshBody>,
) -> Result<Json<DeviceAuthResponse>, ApiError> {
    let (principal, tokens) = state
        .runtime
        .auth
        .refresh_device_session(
            body.refresh_token.expose_secret(),
            body.app_version.as_deref(),
            ctx.client_ip_string(),
            ctx.user_agent.clone(),
        )
        .await?;
    Ok(Json(DeviceAuthResponse::from_pair(principal, tokens)))
}

#[utoipa::path(
    post,
    path = "/auth/device/logout",
    tag = "Auth",
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses(
        (status = 204, description = "Device session revoked"),
        (status = 403, description = "Interactive session required", body = ErrorEnvelope)
    )
)]
pub(super) async fn device_logout(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionUser(principal): SessionUser,
) -> Result<StatusCode, ApiError> {
    if let Some(ref token_hash) = principal.session_token_hash {
        state
            .runtime
            .auth
            .logout_device_session(token_hash, ctx.audit_context())
            .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}
