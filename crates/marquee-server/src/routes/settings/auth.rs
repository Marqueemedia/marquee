//! Authentication provider settings and OIDC/Jellyfin connectivity test HTTP routes (`/settings/auth/*`).
//!
//! Delegates auth settings persistence, OIDC discovery tests, and Jellyfin login tests to
//! `marquee-core::settings`, `marquee-core::auth`, and `marquee-core::external_auth`.
//! Invariants: reads require an interactive `SessionUser` with `system.settings`; provider
//! mutations require an interactive effective-Admin session (`AdminSessionSystemSettingsAndUsers`)
//! and never return plaintext secrets.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AuthSettings, AuthSettingsView, ForwardAuthConfig, JellyfinAuthConfig, OidcPublicConfig,
    PlexAuthConfig, UpdateAuthSettingsInput,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{
    AdminSessionSystemSettingsAndUsers, ServerState, SessionSystemSettingsAndUsers, SessionUser,
};
use crate::proxy::RequestContext;

const MAX_ALLOWED_MACHINE_IDS: usize = 128;
const MAX_GROUP_ROLE_MAP_ENTRIES: usize = 128;

fn default_true_dto() -> bool {
    true
}

fn default_oidc_scopes_dto() -> String {
    "openid profile email".to_string()
}

fn default_auto_role_dto() -> String {
    "User".to_string()
}

fn default_group_claim_dto() -> String {
    "groups".to_string()
}

fn default_jellyfin_server_type_dto() -> String {
    "jellyfin".to_string()
}

fn default_forward_auth_preset_dto() -> String {
    "custom".to_string()
}

fn default_group_delimiter_dto() -> String {
    ",".to_string()
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct OidcPublicConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default = "default_oidc_scopes_dto")]
    pub scopes: String,
    #[serde(default = "default_group_claim_dto")]
    pub group_claim: String,
    #[serde(default)]
    pub group_role_map: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role_dto")]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

impl Default for OidcPublicConfigDto {
    fn default() -> Self {
        OidcPublicConfig::default().into()
    }
}

impl From<OidcPublicConfig> for OidcPublicConfigDto {
    fn from(c: OidcPublicConfig) -> Self {
        Self {
            enabled: c.enabled,
            display_name: c.display_name,
            issuer_url: c.issuer_url,
            client_id: c.client_id,
            scopes: c.scopes,
            group_claim: c.group_claim,
            group_role_map: c.group_role_map,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            allow_insecure_tls: c.allow_insecure_tls,
        }
    }
}

impl From<OidcPublicConfigDto> for OidcPublicConfig {
    fn from(c: OidcPublicConfigDto) -> Self {
        Self {
            enabled: c.enabled,
            display_name: c.display_name,
            issuer_url: c.issuer_url,
            client_id: c.client_id,
            scopes: c.scopes,
            group_claim: c.group_claim,
            group_role_map: c.group_role_map,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            allow_insecure_tls: c.allow_insecure_tls,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PlexAuthConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role_dto")]
    pub default_role: String,
    #[serde(default = "default_true_dto")]
    pub require_server_access: bool,
    #[serde(default)]
    pub allowed_machine_ids: Vec<String>,
}

impl Default for PlexAuthConfigDto {
    fn default() -> Self {
        PlexAuthConfig::default().into()
    }
}

impl From<PlexAuthConfig> for PlexAuthConfigDto {
    fn from(c: PlexAuthConfig) -> Self {
        Self {
            enabled: c.enabled,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            require_server_access: c.require_server_access,
            allowed_machine_ids: c.allowed_machine_ids,
        }
    }
}

impl From<PlexAuthConfigDto> for PlexAuthConfig {
    fn from(c: PlexAuthConfigDto) -> Self {
        Self {
            enabled: c.enabled,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            require_server_access: c.require_server_access,
            allowed_machine_ids: c.allowed_machine_ids,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct JellyfinAuthConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_jellyfin_server_type_dto")]
    pub server_type: String,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role_dto")]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

impl Default for JellyfinAuthConfigDto {
    fn default() -> Self {
        JellyfinAuthConfig::default().into()
    }
}

impl From<JellyfinAuthConfig> for JellyfinAuthConfigDto {
    fn from(c: JellyfinAuthConfig) -> Self {
        Self {
            enabled: c.enabled,
            server_type: c.server_type,
            server_url: c.server_url,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            allow_insecure_tls: c.allow_insecure_tls,
        }
    }
}

impl From<JellyfinAuthConfigDto> for JellyfinAuthConfig {
    fn from(c: JellyfinAuthConfigDto) -> Self {
        Self {
            enabled: c.enabled,
            server_type: c.server_type,
            server_url: c.server_url,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
            allow_insecure_tls: c.allow_insecure_tls,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ForwardAuthConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_forward_auth_preset_dto")]
    pub preset: String,
    #[serde(default)]
    pub user_header: String,
    #[serde(default)]
    pub email_header: String,
    #[serde(default)]
    pub groups_header: String,
    #[serde(default = "default_group_delimiter_dto")]
    pub group_delimiter: String,
    #[serde(default)]
    pub group_role_map: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default = "default_auto_role_dto")]
    pub default_role: String,
}

impl Default for ForwardAuthConfigDto {
    fn default() -> Self {
        ForwardAuthConfig::default().into()
    }
}

impl From<ForwardAuthConfig> for ForwardAuthConfigDto {
    fn from(c: ForwardAuthConfig) -> Self {
        Self {
            enabled: c.enabled,
            preset: c.preset,
            user_header: c.user_header,
            email_header: c.email_header,
            groups_header: c.groups_header,
            group_delimiter: c.group_delimiter,
            group_role_map: c.group_role_map,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
        }
    }
}

impl From<ForwardAuthConfigDto> for ForwardAuthConfig {
    fn from(c: ForwardAuthConfigDto) -> Self {
        Self {
            enabled: c.enabled,
            preset: c.preset,
            user_header: c.user_header,
            email_header: c.email_header,
            groups_header: c.groups_header,
            group_delimiter: c.group_delimiter,
            group_role_map: c.group_role_map,
            auto_provision: c.auto_provision,
            default_role: c.default_role,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AuthSettingsResponse {
    pub local_auth_enabled: bool,
    pub session_lifetime_days: i64,
    pub oidc: OidcPublicConfigDto,
    pub plex: PlexAuthConfigDto,
    pub jellyfin: JellyfinAuthConfigDto,
    pub forward_auth: ForwardAuthConfigDto,
    pub has_oidc_client_secret: bool,
    pub trusted_proxies_configured: bool,
}

impl AuthSettingsResponse {
    fn from_view(v: AuthSettingsView, trusted_proxies_configured: bool) -> Self {
        Self {
            local_auth_enabled: v.settings.local_auth_enabled,
            session_lifetime_days: v.settings.session_lifetime_days,
            oidc: v.settings.oidc.into(),
            plex: v.settings.plex.into(),
            jellyfin: v.settings.jellyfin.into(),
            forward_auth: v.settings.forward_auth.into(),
            has_oidc_client_secret: v.has_oidc_client_secret,
            trusted_proxies_configured,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TestOidcDiscoveryBody {
    pub issuer_url: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TestOidcDiscoveryResponse {
    pub issuer: String,
    pub authorization_endpoint: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct TestJellyfinAuthBody {
    pub server_url: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TestJellyfinAuthResponse {
    pub server_name: String,
    pub version: String,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateAuthSettingsBody {
    pub local_auth_enabled: bool,
    pub session_lifetime_days: i64,
    #[serde(default)]
    pub oidc: OidcPublicConfigDto,
    #[serde(default)]
    pub plex: PlexAuthConfigDto,
    #[serde(default)]
    pub jellyfin: JellyfinAuthConfigDto,
    #[serde(default)]
    pub forward_auth: ForwardAuthConfigDto,
    #[schema(value_type = Option<String>)]
    pub oidc_client_secret: Option<SecretString>,
}

impl fmt::Debug for UpdateAuthSettingsBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateAuthSettingsBody")
            .field("local_auth_enabled", &self.local_auth_enabled)
            .field("session_lifetime_days", &self.session_lifetime_days)
            .field("oidc", &self.oidc)
            .field("plex", &self.plex)
            .field("jellyfin", &self.jellyfin)
            .field("forward_auth", &self.forward_auth)
            .field(
                "oidc_client_secret",
                &self.oidc_client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[utoipa::path(
    get,
    path = "/settings/auth",
    tag = "Settings",
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Authentication settings (secrets redacted)", body = AuthSettingsResponse),
        (status = 403, description = "Requires interactive session with system.settings", body = ErrorEnvelope)
    )
)]
async fn get_auth(
    State(state): State<Arc<ServerState>>,
    SessionUser(principal): SessionUser,
) -> Result<Json<AuthSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.settings.get_auth().await?;
    let trusted_proxies_configured = !state.proxy.snapshot().trusted_proxies.is_empty();
    Ok(Json(AuthSettingsResponse::from_view(
        cfg,
        trusted_proxies_configured,
    )))
}

#[utoipa::path(
    put,
    path = "/settings/auth",
    tag = "Settings",
    request_body = UpdateAuthSettingsBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Authentication settings updated", body = AuthSettingsResponse),
        (status = 403, description = "Requires interactive Admin session with system.settings and system.users", body = ErrorEnvelope)
    )
)]
async fn update_auth(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AdminSessionSystemSettingsAndUsers(principal): AdminSessionSystemSettingsAndUsers,
    Json(body): Json<UpdateAuthSettingsBody>,
) -> Result<Json<AuthSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    principal.require_admin_session()?;
    if body.plex.allowed_machine_ids.len() > MAX_ALLOWED_MACHINE_IDS {
        return Err(ApiError::validation(
            "plex.allowed_machine_ids",
            format!(
                "plex.allowed_machine_ids must contain at most {MAX_ALLOWED_MACHINE_IDS} entries"
            ),
        ));
    }
    if body.oidc.group_role_map.len() > MAX_GROUP_ROLE_MAP_ENTRIES {
        return Err(ApiError::validation(
            "oidc.group_role_map",
            format!(
                "oidc.group_role_map must contain at most {MAX_GROUP_ROLE_MAP_ENTRIES} entries"
            ),
        ));
    }
    if body.forward_auth.group_role_map.len() > MAX_GROUP_ROLE_MAP_ENTRIES {
        return Err(ApiError::validation(
            "forward_auth.group_role_map",
            format!(
                "forward_auth.group_role_map must contain at most {MAX_GROUP_ROLE_MAP_ENTRIES} entries"
            ),
        ));
    }
    let prev_fa = state
        .runtime
        .settings
        .get_auth()
        .await
        .ok()
        .map(|a| a.settings.forward_auth);
    let oidc_secret_updated = body.oidc_client_secret.is_some();
    let updated = state
        .runtime
        .settings
        .update_auth_for_actor_context(
            UpdateAuthSettingsInput {
                settings: AuthSettings {
                    local_auth_enabled: body.local_auth_enabled,
                    session_lifetime_days: body.session_lifetime_days,
                    oidc: body.oidc.into(),
                    plex: body.plex.into(),
                    jellyfin: body.jellyfin.into(),
                    forward_auth: body.forward_auth.into(),
                },
                oidc_client_secret: body
                    .oidc_client_secret
                    .map(|s| s.expose_secret().to_string()),
            },
            Some(principal.user_id),
            Some(&principal.permissions),
        )
        .await?;
    // Flush cached OIDC discovery & JWKS immediately so issuer/client edits take effect right away (FED-06).
    state.runtime.external_auth.clear_oidc_caches().await;
    // If Forward-Auth was disabled or its identity/group/default-role rules changed, revoke
    // persisted `forward_auth` sessions in DB and invalidate caches/SSE streams so clients
    // re-authenticate through `POST /auth/forward` and reconcile synced roles (`FED-04`).
    if let Some(prev) = prev_fa {
        let next_fa = &updated.settings.forward_auth;
        let fa_security_changed = (prev.enabled && !next_fa.enabled)
            || prev.effective_headers() != next_fa.effective_headers()
            || prev.group_role_map != next_fa.group_role_map
            || prev.default_role != next_fa.default_role;
        if fa_security_changed {
            state
                .runtime
                .auth
                .revoke_sessions_by_provider("forward_auth")
                .await?;
        }
    }
    state
        .record_audit(
            Some(principal.user_id),
            "settings.auth_updated",
            None,
            &ctx,
            json!({
                "local_auth_enabled": updated.settings.local_auth_enabled,
                "session_lifetime_days": updated.settings.session_lifetime_days,
                "oidc_enabled": updated.settings.oidc.enabled,
                "oidc_auto_provision": updated.settings.oidc.auto_provision,
                "oidc_default_role": updated.settings.oidc.default_role,
                "oidc_secret_updated": oidc_secret_updated,
                "plex_enabled": updated.settings.plex.enabled,
                "plex_auto_provision": updated.settings.plex.auto_provision,
                "plex_default_role": updated.settings.plex.default_role,
                "jellyfin_enabled": updated.settings.jellyfin.enabled,
                "jellyfin_auto_provision": updated.settings.jellyfin.auto_provision,
                "jellyfin_default_role": updated.settings.jellyfin.default_role,
                "forward_auth_enabled": updated.settings.forward_auth.enabled,
                "forward_auth_auto_provision": updated.settings.forward_auth.auto_provision,
                "forward_auth_default_role": updated.settings.forward_auth.default_role,
            }),
        )
        .await;
    let trusted_proxies_configured = !state.proxy.snapshot().trusted_proxies.is_empty();
    Ok(Json(AuthSettingsResponse::from_view(
        updated,
        trusted_proxies_configured,
    )))
}

#[utoipa::path(
    post,
    path = "/settings/auth/oidc/test",
    tag = "Settings",
    request_body = TestOidcDiscoveryBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "OIDC discovery succeeded", body = TestOidcDiscoveryResponse),
        (status = 400, description = "Invalid issuer URL", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with system.settings and system.users", body = ErrorEnvelope),
        (status = 503, description = "OIDC discovery failed", body = ErrorEnvelope)
    )
)]
async fn test_oidc_discovery(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettingsAndUsers(principal): SessionSystemSettingsAndUsers,
    Json(body): Json<TestOidcDiscoveryBody>,
) -> Result<Json<TestOidcDiscoveryResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state
        .runtime
        .external_auth
        .test_oidc_discovery(&body.issuer_url, body.allow_insecure_tls)
        .await?;
    Ok(Json(TestOidcDiscoveryResponse {
        issuer: res.issuer,
        authorization_endpoint: res.authorization_endpoint,
    }))
}

#[utoipa::path(
    post,
    path = "/settings/auth/jellyfin/test",
    tag = "Settings",
    request_body = TestJellyfinAuthBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Jellyfin/Emby connection succeeded", body = TestJellyfinAuthResponse),
        (status = 400, description = "Invalid server URL", body = ErrorEnvelope),
        (status = 403, description = "Requires interactive session with system.settings and system.users", body = ErrorEnvelope),
        (status = 503, description = "Jellyfin/Emby connection failed", body = ErrorEnvelope)
    )
)]
async fn test_jellyfin_auth(
    State(state): State<Arc<ServerState>>,
    SessionSystemSettingsAndUsers(principal): SessionSystemSettingsAndUsers,
    Json(body): Json<TestJellyfinAuthBody>,
) -> Result<Json<TestJellyfinAuthResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state
        .runtime
        .external_auth
        .test_jellyfin_connection(&body.server_url, body.allow_insecure_tls)
        .await?;
    Ok(Json(TestJellyfinAuthResponse {
        server_name: res.server_name,
        version: res.version,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_auth, update_auth))
        .routes(routes!(test_oidc_discovery))
        .routes(routes!(test_jellyfin_auth))
}
