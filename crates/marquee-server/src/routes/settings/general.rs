//! General settings and reverse-proxy diagnostics HTTP routes (`/settings/general*`).
//!
//! Delegates persistence to `marquee-core::settings` and coordinates serialized runtime reloads of
//! `ProxyConfigHandle` and active tracing log levels.
//! Invariants: requires `system.settings`; changing security fields (`trusted_proxies`, `public_url`,
//! `frame_ancestors`) requires an interactive Admin session with `system.users` and invalidates Forward-Auth streams on trust changes.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Extension, Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::GeneralSettings;

use crate::error::ApiError;
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::{
    RequestContext, parse_public_url_strict, parse_trusted_proxies_strict,
    validate_frame_ancestors,
};

fn default_frame_ancestors_dto() -> String {
    "'self'".to_string()
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct GeneralSettingsDto {
    pub instance_name: String,
    pub public_url: String,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    #[serde(default = "default_frame_ancestors_dto")]
    pub frame_ancestors: String,
    pub timezone: String,
    pub language: String,
    pub log_level: String,
    pub analytics_enabled: bool,
}

impl From<GeneralSettings> for GeneralSettingsDto {
    fn from(s: GeneralSettings) -> Self {
        Self {
            instance_name: s.instance_name,
            public_url: s.public_url,
            trusted_proxies: s.trusted_proxies,
            frame_ancestors: s.frame_ancestors,
            timezone: s.timezone,
            language: s.language,
            log_level: s.log_level,
            analytics_enabled: s.analytics_enabled,
        }
    }
}

impl From<GeneralSettingsDto> for GeneralSettings {
    fn from(s: GeneralSettingsDto) -> Self {
        Self {
            instance_name: s.instance_name,
            public_url: s.public_url,
            trusted_proxies: s.trusted_proxies,
            frame_ancestors: s.frame_ancestors,
            timezone: s.timezone,
            language: s.language,
            log_level: s.log_level,
            analytics_enabled: s.analytics_enabled,
            ..Default::default()
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ObservedProxyHeadersDto {
    pub host: Option<String>,
    pub x_forwarded_for: Option<String>,
    pub x_forwarded_proto: Option<String>,
    pub x_forwarded_host: Option<String>,
    pub cf_connecting_ip: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProxyDiagnosticsResponse {
    pub observed_peer_ip: Option<String>,
    pub effective_client_ip: Option<String>,
    pub effective_origin: Option<String>,
    pub is_https: bool,
    pub matched_trusted_proxy: bool,
    pub active_public_url: Option<String>,
    pub active_trusted_proxies: Vec<String>,
    pub active_base_path: String,
    pub mounted_base_path: String,
    pub active_frame_ancestors: String,
    pub observed_headers: ObservedProxyHeadersDto,
    pub detected_forward_auth_headers: BTreeMap<String, String>,
    pub oidc_callback_url: String,
    pub plex_callback_url: String,
    pub suggestions: Vec<String>,
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    let joined = headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        return None;
    }
    let sanitized: String = joined
        .chars()
        .filter(|c| !c.is_control())
        .take(512)
        .collect();
    let trimmed = sanitized.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateGeneralSettingsBody {
    pub instance_name: String,
    #[serde(default)]
    pub public_url: Option<String>,
    #[serde(default)]
    pub trusted_proxies: Option<Vec<String>>,
    #[serde(default)]
    pub frame_ancestors: Option<String>,
    pub timezone: String,
    pub language: String,
    pub log_level: String,
    pub analytics_enabled: bool,
}

fn merge_effective_proxy_defaults(
    mut cfg: GeneralSettings,
    proxy: &crate::proxy::ProxyConfig,
) -> GeneralSettings {
    if cfg.public_url.trim().is_empty()
        && let Some(url) = proxy.public_url_string()
    {
        cfg.public_url = url;
    }
    if cfg.trusted_proxies.is_empty() && !proxy.trusted_proxies.is_empty() {
        cfg.trusted_proxies = proxy
            .trusted_proxies
            .iter()
            .map(ToString::to_string)
            .collect();
    }
    if cfg.frame_ancestors.trim().is_empty() {
        cfg.frame_ancestors = proxy.frame_ancestors.clone();
    }
    cfg
}

#[utoipa::path(
    get,
    path = "/settings/general",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "General settings", body = GeneralSettingsDto))
)]
async fn get_general(
    State(state): State<Arc<ServerState>>,
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<GeneralSettingsDto>, ApiError> {
    let proxy_snap = state.proxy.snapshot();
    let saved = state
        .runtime
        .settings
        .get_general_saved()
        .await?
        .unwrap_or_default();
    let cfg = merge_effective_proxy_defaults(saved, &proxy_snap);
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/general",
    tag = "Settings",
    request_body = UpdateGeneralSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "General settings updated", body = GeneralSettingsDto))
)]
async fn update_general(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateGeneralSettingsBody>,
) -> Result<Json<GeneralSettingsDto>, ApiError> {
    // Serialize DB write + ProxyConfigHandle/log-level reload so concurrent PUTs cannot
    // leave runtime state diverged from the database.
    let _reload_guard = state.general_settings_lock.lock().await;

    let proxy_snap = state.proxy.snapshot();
    let existing_saved = state
        .runtime
        .settings
        .get_general_saved()
        .await?
        .unwrap_or_default();

    // Enforce Admin interactive session before strict parsing when any supplied security field
    // differs from the persisted value so unauthorized callers receive 403 rather than 400.
    let raw_security_changed = body
        .public_url
        .as_deref()
        .is_some_and(|raw| raw.trim() != existing_saved.public_url.trim())
        || body
            .trusted_proxies
            .as_ref()
            .is_some_and(|list| list != &existing_saved.trusted_proxies)
        || body
            .frame_ancestors
            .as_deref()
            .is_some_and(|raw| raw.trim() != existing_saved.frame_ancestors.trim());
    if raw_security_changed {
        principal.require_permission("system.users")?;
        principal.require_admin_session()?;
    }

    let public_url = match body.public_url {
        Some(raw) => raw,
        None => existing_saved.public_url.clone(),
    };
    let raw_trusted_proxies = match body.trusted_proxies {
        Some(list) => list,
        None => existing_saved.trusted_proxies.clone(),
    };
    let raw_frame_ancestors = match body.frame_ancestors {
        Some(fa) => fa,
        None => existing_saved.frame_ancestors.clone(),
    };

    // Validate reverse-proxy fields before persisting so invalid CIDRs/URLs/CSP
    // never get saved or leave runtime state diverged from the database.
    parse_public_url_strict(&public_url).map_err(ApiError::BadRequest)?;
    let parsed_proxies =
        parse_trusted_proxies_strict(&raw_trusted_proxies).map_err(ApiError::BadRequest)?;
    let trusted_proxies: Vec<String> = parsed_proxies.iter().map(ToString::to_string).collect();
    let frame_ancestors = if raw_frame_ancestors.trim().is_empty() {
        String::new()
    } else {
        validate_frame_ancestors(&raw_frame_ancestors).map_err(ApiError::BadRequest)?
    };

    let next_settings = GeneralSettings {
        instance_name: body.instance_name,
        public_url,
        trusted_proxies,
        frame_ancestors,
        timezone: body.timezone,
        language: body.language,
        log_level: body.log_level,
        analytics_enabled: body.analytics_enabled,
        update_branch: existing_saved.update_branch,
    };

    // Security-sensitive network/framing fields (`trusted_proxies`, `public_url`,
    // `frame_ancestors`) require an interactive Admin session (F-10) — compare both persisted DB
    // values and effective runtime proxy state so env-var fallbacks cannot mask DB wipes.
    let preview_proxy = proxy_snap.apply_general(&next_settings);
    let saved_security_changed = next_settings.public_url.trim()
        != existing_saved.public_url.trim()
        || next_settings.trusted_proxies != existing_saved.trusted_proxies
        || next_settings.frame_ancestors.trim() != existing_saved.frame_ancestors.trim();
    let security_fields_changed = saved_security_changed
        || preview_proxy.trusted_proxies != proxy_snap.trusted_proxies
        || preview_proxy.public_origin != proxy_snap.public_origin
        || preview_proxy.base_path != proxy_snap.base_path
        || preview_proxy.frame_ancestors != proxy_snap.frame_ancestors;
    if security_fields_changed {
        principal.require_permission("system.users")?;
        principal.require_admin_session()?;
    }

    let updated = state
        .runtime
        .settings
        .update_general_preserving_branch_for_actor_context_with_proxy(
            next_settings,
            Some(principal.user_id),
            Some(&principal.permissions),
            matches!(principal.auth_method, marquee_core::AuthMethod::Session),
            principal.api_key_id.is_some(),
            proxy_snap.has_env_trusted_proxies(),
        )
        .await?;
    let reloaded_proxy = state.proxy.reload_from_general(&updated);
    if reloaded_proxy.trusted_proxies != proxy_snap.trusted_proxies {
        // Close live Forward-Auth SSE streams when proxy trust boundaries change (`FED-04`).
        state.runtime.auth.sessions().invalidate_all().await;
    }
    if !crate::logging::is_rust_log_overridden() {
        if !crate::logging::apply_log_level(&updated.log_level) {
            tracing::debug!(
                log_level = %updated.log_level,
                "tracing filter reload handle unavailable; log_level saved for next restart"
            );
        }
    } else {
        tracing::debug!(
            log_level = %updated.log_level,
            "persisted log_level updated, but RUST_LOG environment override remains active"
        );
    }
    drop(_reload_guard);
    let effective_view = merge_effective_proxy_defaults(updated, &reloaded_proxy);
    tracing::info!(
        public_url = %effective_view.public_url,
        trusted_proxies = effective_view.trusted_proxies.len(),
        "runtime reverse-proxy settings updated"
    );
    state
        .record_audit(
            Some(principal.user_id),
            "settings.general_updated",
            None,
            &ctx,
            json!({
                "instance_name": effective_view.instance_name,
                "log_level": effective_view.log_level,
                "public_url": effective_view.public_url,
                "trusted_proxies": effective_view.trusted_proxies,
                "frame_ancestors": effective_view.frame_ancestors,
            }),
        )
        .await;
    Ok(Json(effective_view.into()))
}

#[utoipa::path(
    get,
    path = "/settings/general/proxy-diagnostics",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Observed reverse-proxy headers and callback diagnostics", body = ProxyDiagnosticsResponse))
)]
async fn get_proxy_diagnostics(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(_principal): RequireSystemSettings,
    headers: HeaderMap,
) -> Result<Json<ProxyDiagnosticsResponse>, ApiError> {
    let general = state.runtime.settings.get_general().await?;
    let auth_settings = state.runtime.settings.get_auth_public().await?;

    let observed_headers = ObservedProxyHeadersDto {
        host: header_str(&headers, "host"),
        x_forwarded_for: header_str(&headers, "x-forwarded-for"),
        x_forwarded_proto: header_str(&headers, "x-forwarded-proto"),
        x_forwarded_host: header_str(&headers, "x-forwarded-host"),
        cf_connecting_ip: header_str(&headers, "cf-connecting-ip"),
    };

    let (fa_user, fa_email, fa_groups, _) = auth_settings.forward_auth.effective_headers();
    let mut detected_forward_auth_headers = BTreeMap::new();
    for hname in [
        fa_user,
        fa_email,
        fa_groups,
        "remote-user",
        "x-forwarded-user",
        "x-authentik-username",
        "tailscale-user-login",
        "cf-access-authenticated-user-email",
    ] {
        let key = hname.trim().to_ascii_lowercase();
        if !key.is_empty()
            && !detected_forward_auth_headers.contains_key(&key)
            && let Some(val) = header_str(&headers, &key)
        {
            detected_forward_auth_headers.insert(key, val);
        }
    }

    let proxy = state.proxy.snapshot();
    let active_public_url = proxy.public_url_string();
    let base_origin = if !general.public_url.trim().is_empty() {
        general.public_url.trim().trim_end_matches('/').to_string()
    } else if let Some(ref url) = active_public_url {
        url.clone()
    } else if let Some(origin) = ctx.effective_origin() {
        format!("{}{}", origin.trim_end_matches('/'), proxy.mounted_base_path)
    } else {
        "http://localhost:9898".to_string()
    };

    let mut suggestions = Vec::new();
    let has_forwarded = observed_headers.x_forwarded_for.is_some()
        || observed_headers.x_forwarded_proto.is_some()
        || observed_headers.x_forwarded_host.is_some();
    if has_forwarded && !ctx.is_trusted_proxy {
        suggestions.push(
            "X-Forwarded-* headers were received, but the TCP peer IP is not in Trusted Proxies. Add your proxy IP or subnet in Network & URLs (or click Trust IP) and save — changes apply immediately."
                .to_string(),
        );
    }
    if base_origin.starts_with("https://") && !ctx.is_https {
        suggestions.push(
            "Public URL uses HTTPS, but the current request was not detected as HTTPS. Ensure your reverse proxy sends X-Forwarded-Proto: https and is listed in Trusted Proxies."
                .to_string(),
        );
    }
    if auth_settings.forward_auth.enabled && !ctx.is_trusted_proxy {
        suggestions.push(
            "Forward-Auth is enabled, but this request did not come from a trusted proxy. Forward-Auth headers are ignored for untrusted peers."
                .to_string(),
        );
    }
    if proxy.base_path != proxy.mounted_base_path {
        suggestions.push(format!(
            "Public URL subpath changed from '{}' to '{}'. Restart Marquee to re-mount routes under the new subpath.",
            if proxy.mounted_base_path.is_empty() {
                "/"
            } else {
                &proxy.mounted_base_path
            },
            if proxy.base_path.is_empty() {
                "/"
            } else {
                &proxy.base_path
            },
        ));
    }

    Ok(Json(ProxyDiagnosticsResponse {
        observed_peer_ip: ctx.peer_ip.map(|ip| ip.to_string()),
        effective_client_ip: ctx.client_ip_string(),
        effective_origin: ctx.effective_origin(),
        is_https: ctx.is_https,
        matched_trusted_proxy: ctx.is_trusted_proxy,
        active_public_url,
        active_trusted_proxies: proxy
            .trusted_proxies
            .iter()
            .map(ToString::to_string)
            .collect(),
        active_base_path: proxy.base_path.clone(),
        mounted_base_path: proxy.mounted_base_path.clone(),
        active_frame_ancestors: proxy.frame_ancestors.clone(),
        observed_headers,
        detected_forward_auth_headers,
        oidc_callback_url: format!("{base_origin}/auth/oidc/callback"),
        plex_callback_url: format!("{base_origin}/login"),
        suggestions,
    }))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_general, update_general))
        .routes(routes!(get_proxy_diagnostics))
}
