use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    AuthMethod, AuthSettings, AuthSettingsView, AutomationSettings, AutomationSettingsView,
    EnqueueJobRequest, ExternalAuthUsersView, ExternalLinkedUserView, ExternalServerUserView,
    ForwardAuthConfig, GeneralSettings, GrantExternalUserInput, JOB_ANIME_MAPPING_SYNC,
    JellyfinAuthConfig, MarqueeUserOptionView, MetadataSettings, MetadataSettingsView,
    OidcPublicConfig, PlexAuthConfig, TvMazeTestOutcome, UpdateAuthSettingsInput,
    UpdateAutomationSettingsInput, UpdateMetadataSettingsInput,
};
use marquee_domain::{MediaServerId, QueueClass};
use marquee_integrations::{TmdbTestOutcome, TvdbTestOutcome};

use crate::error::{ApiError, ErrorEnvelope};
use crate::middleware::{AuthUser, ServerState};
use crate::proxy::{
    RequestContext, parse_public_url_strict, parse_trusted_proxies_strict,
    validate_frame_ancestors,
};
use crate::routes::jobs::AsyncJobAcceptedResponse;

fn default_frame_ancestors_dto() -> String {
    "'self'".to_string()
}

fn default_true_dto() -> bool {
    true
}

fn default_max_stalled_mins_dto() -> i32 {
    180
}

fn default_max_metadata_mins_dto() -> i32 {
    60
}

fn default_sweep_batch_size_dto() -> i32 {
    25
}

fn default_sweep_cooldown_hours_dto() -> i32 {
    24
}

fn default_max_auto_grabs_per_hour_dto() -> i32 {
    10
}

fn default_protocol_preference_dto() -> String {
    "none".to_string()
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

#[derive(Debug, Default, Serialize, Deserialize, ToSchema)]
pub struct OidcPublicConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub issuer_url: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub scopes: String,
    #[serde(default = "default_group_claim_dto")]
    pub group_claim: String,
    #[serde(default)]
    pub group_role_map: BTreeMap<String, String>,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default)]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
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

#[derive(Debug, Default, Serialize, Deserialize, ToSchema)]
pub struct PlexAuthConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default)]
    pub default_role: String,
    #[serde(default)]
    pub require_server_access: bool,
    #[serde(default)]
    pub allowed_machine_ids: Vec<String>,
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

#[derive(Debug, Default, Serialize, Deserialize, ToSchema)]
pub struct JellyfinAuthConfigDto {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_jellyfin_server_type_dto")]
    pub server_type: String,
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub auto_provision: bool,
    #[serde(default)]
    pub default_role: String,
    #[serde(default)]
    pub allow_insecure_tls: bool,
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

#[derive(Debug, Default, Serialize, Deserialize, ToSchema)]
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
    #[serde(default)]
    pub default_role: String,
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
    pub oidc_client_secret: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct AutomationSettingsDto {
    pub rss_sync_interval_minutes: i32,
    pub missing_upgrade_sweep_interval_minutes: i32,
    pub cdh_interval_seconds: i32,
    pub max_concurrent_downloads: i32,
    pub auto_search_on_add: bool,
    pub auto_blocklist_on_failure: bool,
    pub seadex_enabled: bool,
    pub seadex_preferred_bonus: i32,
    pub seadex_best_bonus: i32,
    pub bad_groups_enabled: bool,
    #[serde(default)]
    pub stalled_cleanup_enabled: bool,
    #[serde(default = "default_max_stalled_mins_dto")]
    pub max_stalled_mins: i32,
    #[serde(default = "default_max_metadata_mins_dto")]
    pub max_metadata_mins: i32,
    #[serde(default = "default_sweep_batch_size_dto")]
    pub sweep_batch_size: i32,
    #[serde(default = "default_sweep_cooldown_hours_dto")]
    pub sweep_cooldown_hours: i32,
    #[serde(default = "default_max_auto_grabs_per_hour_dto")]
    pub max_auto_grabs_per_hour: i32,
    #[serde(default)]
    pub default_seed_ratio_limit: Option<f64>,
    #[serde(default)]
    pub default_seed_time_limit_mins: Option<i32>,
    #[serde(default = "default_protocol_preference_dto")]
    pub protocol_preference: String,
    #[serde(default = "default_true_dto")]
    pub broadcast_pre_air_guard_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub warn_on_copy_fallback: bool,
    #[serde(default)]
    pub cross_seed_webhook_url: Option<String>,
    #[serde(default)]
    pub has_cross_seed_api_key: bool,
    /// Optional secret update on PUT (`None` preserves existing, `Some("")` clears).
    #[serde(default, skip_serializing)]
    pub cross_seed_api_key: Option<String>,
}

impl From<AutomationSettingsView> for AutomationSettingsDto {
    fn from(v: AutomationSettingsView) -> Self {
        let s = v.settings;
        Self {
            rss_sync_interval_minutes: s.rss_sync_interval_minutes,
            missing_upgrade_sweep_interval_minutes: s.missing_upgrade_sweep_interval_minutes,
            cdh_interval_seconds: s.cdh_interval_seconds,
            max_concurrent_downloads: s.max_concurrent_downloads,
            auto_search_on_add: s.auto_search_on_add,
            auto_blocklist_on_failure: s.auto_blocklist_on_failure,
            seadex_enabled: s.seadex_enabled,
            seadex_preferred_bonus: s.seadex_preferred_bonus,
            seadex_best_bonus: s.seadex_best_bonus,
            bad_groups_enabled: s.bad_groups_enabled,
            stalled_cleanup_enabled: s.stalled_cleanup_enabled,
            max_stalled_mins: s.max_stalled_mins,
            max_metadata_mins: s.max_metadata_mins,
            sweep_batch_size: s.sweep_batch_size,
            sweep_cooldown_hours: s.sweep_cooldown_hours,
            max_auto_grabs_per_hour: s.max_auto_grabs_per_hour,
            default_seed_ratio_limit: s.default_seed_ratio_limit,
            default_seed_time_limit_mins: s.default_seed_time_limit_mins,
            protocol_preference: s.protocol_preference,
            broadcast_pre_air_guard_enabled: s.broadcast_pre_air_guard_enabled,
            warn_on_copy_fallback: s.warn_on_copy_fallback,
            cross_seed_webhook_url: s.cross_seed_webhook_url,
            has_cross_seed_api_key: v.has_cross_seed_api_key,
            cross_seed_api_key: None,
        }
    }
}

impl From<AutomationSettingsDto> for UpdateAutomationSettingsInput {
    fn from(s: AutomationSettingsDto) -> Self {
        Self {
            settings: AutomationSettings {
                rss_sync_interval_minutes: s.rss_sync_interval_minutes,
                missing_upgrade_sweep_interval_minutes: s.missing_upgrade_sweep_interval_minutes,
                cdh_interval_seconds: s.cdh_interval_seconds,
                max_concurrent_downloads: s.max_concurrent_downloads,
                auto_search_on_add: s.auto_search_on_add,
                auto_blocklist_on_failure: s.auto_blocklist_on_failure,
                seadex_enabled: s.seadex_enabled,
                seadex_preferred_bonus: s.seadex_preferred_bonus,
                seadex_best_bonus: s.seadex_best_bonus,
                bad_groups_enabled: s.bad_groups_enabled,
                stalled_cleanup_enabled: s.stalled_cleanup_enabled,
                max_stalled_mins: s.max_stalled_mins,
                max_metadata_mins: s.max_metadata_mins,
                sweep_batch_size: s.sweep_batch_size,
                sweep_cooldown_hours: s.sweep_cooldown_hours,
                max_auto_grabs_per_hour: s.max_auto_grabs_per_hour,
                default_seed_ratio_limit: s.default_seed_ratio_limit,
                default_seed_time_limit_mins: s.default_seed_time_limit_mins,
                protocol_preference: s.protocol_preference,
                broadcast_pre_air_guard_enabled: s.broadcast_pre_air_guard_enabled,
                warn_on_copy_fallback: s.warn_on_copy_fallback,
                cross_seed_webhook_url: s.cross_seed_webhook_url,
            },
            cross_seed_api_key: s.cross_seed_api_key,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MetadataSettingsResponse {
    pub language: String,
    pub region: String,
    pub include_adult: bool,
    pub prefer_english_titles: bool,
    pub default_episode_ordering: String,
    pub anime_mapping_sync_enabled: bool,
    pub tvmaze_enabled: bool,
    pub tmdb_base_url: String,
    pub tvdb_base_url: String,
    pub has_tmdb_api_key: bool,
    pub has_tvdb_api_key: bool,
    pub has_tvdb_pin: bool,
}

impl From<MetadataSettingsView> for MetadataSettingsResponse {
    fn from(v: MetadataSettingsView) -> Self {
        Self {
            language: v.settings.language,
            region: v.settings.region,
            include_adult: v.settings.include_adult,
            prefer_english_titles: v.settings.prefer_english_titles,
            default_episode_ordering: v.settings.default_episode_ordering,
            anime_mapping_sync_enabled: v.settings.anime_mapping_sync_enabled,
            tvmaze_enabled: v.settings.tvmaze_enabled,
            tmdb_base_url: v.settings.tmdb_base_url,
            tvdb_base_url: v.settings.tvdb_base_url,
            has_tmdb_api_key: v.has_tmdb_api_key,
            has_tvdb_api_key: v.has_tvdb_api_key,
            has_tvdb_pin: v.has_tvdb_pin,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMetadataSettingsBody {
    pub language: String,
    pub region: String,
    pub include_adult: bool,
    pub prefer_english_titles: bool,
    pub default_episode_ordering: String,
    pub anime_mapping_sync_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub tvmaze_enabled: bool,
    #[serde(default)]
    pub tmdb_base_url: String,
    #[serde(default)]
    pub tvdb_base_url: String,
    pub tmdb_api_key: Option<String>,
    pub tvdb_api_key: Option<String>,
    pub tvdb_pin: Option<String>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct TestTmdbBody {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
pub struct TestTvdbBody {
    pub api_key: Option<String>,
    pub pin: Option<String>,
    pub base_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TvMazeTestResponse {
    pub ok: bool,
    pub latency_ms: u64,
}

impl From<TvMazeTestOutcome> for TvMazeTestResponse {
    fn from(v: TvMazeTestOutcome) -> Self {
        Self {
            ok: v.ok,
            latency_ms: v.latency_ms,
        }
    }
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
    AuthUser(principal): AuthUser,
) -> Result<Json<GeneralSettingsDto>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = match state.runtime.settings.get_general_saved().await? {
        Some(saved) => saved,
        None => {
            let proxy_snap = state.proxy.snapshot();
            let mut defaults = GeneralSettings::default();
            if let Some(url) = proxy_snap.public_url_string() {
                defaults.public_url = url;
            }
            if !proxy_snap.trusted_proxies.is_empty() {
                defaults.trusted_proxies = proxy_snap
                    .trusted_proxies
                    .iter()
                    .map(ToString::to_string)
                    .collect();
            }
            defaults.frame_ancestors = proxy_snap.frame_ancestors.clone();
            defaults
        }
    };
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/general",
    tag = "Settings",
    request_body = GeneralSettingsDto,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "General settings updated", body = GeneralSettingsDto))
)]
async fn update_general(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(mut body): Json<GeneralSettingsDto>,
) -> Result<Json<GeneralSettingsDto>, ApiError> {
    principal.require_permission("system.settings")?;

    // Validate reverse-proxy fields before persisting so invalid CIDRs/URLs/CSP
    // never get saved or leave runtime state diverged from the database.
    parse_public_url_strict(&body.public_url).map_err(ApiError::BadRequest)?;
    let parsed_proxies =
        parse_trusted_proxies_strict(&body.trusted_proxies).map_err(ApiError::BadRequest)?;
    body.trusted_proxies = parsed_proxies.iter().map(ToString::to_string).collect();
    body.frame_ancestors =
        validate_frame_ancestors(&body.frame_ancestors).map_err(ApiError::BadRequest)?;

    let updated = state.runtime.settings.update_general(body.into()).await?;
    state.proxy.reload_from_general(&updated);
    if !crate::logging::is_rust_log_overridden() {
        crate::logging::apply_log_level(&updated.log_level);
    } else {
        tracing::debug!(
            log_level = %updated.log_level,
            "persisted log_level updated, but RUST_LOG environment override remains active"
        );
    }
    tracing::info!(
        public_url = %updated.public_url,
        trusted_proxies = updated.trusted_proxies.len(),
        "runtime reverse-proxy settings updated"
    );
    state
        .record_audit(
            Some(principal.user_id),
            "settings.general_updated",
            None,
            &ctx,
            json!({
                "instance_name": updated.instance_name,
                "log_level": updated.log_level,
                "public_url": updated.public_url,
                "trusted_proxies": updated.trusted_proxies,
                "frame_ancestors": updated.frame_ancestors,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/settings/auth",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Authentication settings (secrets redacted)", body = AuthSettingsResponse))
)]
async fn get_auth(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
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
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Authentication settings updated", body = AuthSettingsResponse))
)]
async fn update_auth(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpdateAuthSettingsBody>,
) -> Result<Json<AuthSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let oidc_secret_updated = body.oidc_client_secret.is_some();
    let updated = state
        .runtime
        .settings
        .update_auth(UpdateAuthSettingsInput {
            settings: AuthSettings {
                local_auth_enabled: body.local_auth_enabled,
                session_lifetime_days: body.session_lifetime_days,
                oidc: body.oidc.into(),
                plex: body.plex.into(),
                jellyfin: body.jellyfin.into(),
                forward_auth: body.forward_auth.into(),
            },
            oidc_client_secret: body.oidc_client_secret,
        })
        .await?;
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
                "oidc_secret_updated": oidc_secret_updated,
                "plex_enabled": updated.settings.plex.enabled,
                "jellyfin_enabled": updated.settings.jellyfin.enabled,
                "forward_auth_enabled": updated.settings.forward_auth.enabled,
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
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "OIDC discovery succeeded", body = TestOidcDiscoveryResponse),
        (status = 400, description = "Invalid issuer URL", body = ErrorEnvelope),
        (status = 502, description = "OIDC discovery failed", body = ErrorEnvelope)
    )
)]
async fn test_oidc_discovery(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<TestOidcDiscoveryBody>,
) -> Result<Json<TestOidcDiscoveryResponse>, ApiError> {
    principal.require_permission("system.settings")?;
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
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Jellyfin/Emby connection succeeded", body = TestJellyfinAuthResponse),
        (status = 400, description = "Invalid server URL", body = ErrorEnvelope),
        (status = 502, description = "Jellyfin/Emby connection failed", body = ErrorEnvelope)
    )
)]
async fn test_jellyfin_auth(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<TestJellyfinAuthBody>,
) -> Result<Json<TestJellyfinAuthResponse>, ApiError> {
    principal.require_permission("system.settings")?;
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

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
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
    headers: HeaderMap,
    AuthUser(principal): AuthUser,
) -> Result<Json<ProxyDiagnosticsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let general = state.runtime.settings.get_general().await?;
    let auth = state.runtime.settings.get_auth().await?;

    let observed_headers = ObservedProxyHeadersDto {
        host: header_str(&headers, "host"),
        x_forwarded_for: header_str(&headers, "x-forwarded-for"),
        x_forwarded_proto: header_str(&headers, "x-forwarded-proto"),
        x_forwarded_host: header_str(&headers, "x-forwarded-host"),
        cf_connecting_ip: header_str(&headers, "cf-connecting-ip"),
    };

    let (fa_user, fa_email, fa_groups, _) = auth.settings.forward_auth.effective_headers();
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
    if auth.settings.forward_auth.enabled && !ctx.is_trusted_proxy {
        suggestions.push(
            "Forward-Auth is enabled, but this request did not come from a trusted proxy. Forward-Auth headers are ignored for untrusted peers."
                .to_string(),
        );
    }
    if proxy.base_path != proxy.mounted_base_path {
        suggestions.push(format!(
            "Public URL subpath changed from '{}' to '{}'. Restart Marquee to re-mount routes under the new subpath.",
            if proxy.mounted_base_path.is_empty() { "/" } else { &proxy.mounted_base_path },
            if proxy.base_path.is_empty() { "/" } else { &proxy.base_path },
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

#[utoipa::path(
    get,
    path = "/settings/automation",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Automation settings", body = AutomationSettingsDto))
)]
async fn get_automation(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<AutomationSettingsDto>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.settings.get_automation_view().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/automation",
    tag = "Settings",
    request_body = AutomationSettingsDto,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Automation settings updated", body = AutomationSettingsDto))
)]
async fn update_automation(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Json(body): Json<AutomationSettingsDto>,
) -> Result<Json<AutomationSettingsDto>, ApiError> {
    principal.require_permission("system.settings")?;
    let updated = state
        .runtime
        .settings
        .update_automation_with_secrets(body.into())
        .await?;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    get,
    path = "/settings/metadata",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Metadata provider settings (keys redacted)", body = MetadataSettingsResponse))
)]
async fn get_metadata(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<MetadataSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let cfg = state.runtime.settings.get_metadata().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/metadata",
    tag = "Settings",
    request_body = UpdateMetadataSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Metadata provider settings updated", body = MetadataSettingsResponse))
)]
async fn update_metadata(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Json(body): Json<UpdateMetadataSettingsBody>,
) -> Result<Json<MetadataSettingsResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let tmdb_key_updated = body.tmdb_api_key.is_some();
    let tvdb_key_updated = body.tvdb_api_key.is_some();
    let tvdb_pin_updated = body.tvdb_pin.is_some();
    let updated = state
        .runtime
        .settings
        .update_metadata(UpdateMetadataSettingsInput {
            settings: MetadataSettings {
                language: body.language,
                region: body.region,
                include_adult: body.include_adult,
                prefer_english_titles: body.prefer_english_titles,
                default_episode_ordering: body.default_episode_ordering,
                anime_mapping_sync_enabled: body.anime_mapping_sync_enabled,
                tvmaze_enabled: body.tvmaze_enabled,
                tmdb_base_url: body.tmdb_base_url,
                tvdb_base_url: body.tvdb_base_url,
            },
            tmdb_api_key: body.tmdb_api_key,
            tvdb_api_key: body.tvdb_api_key,
            tvdb_pin: body.tvdb_pin,
        })
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.metadata_updated",
            None,
            &ctx,
            json!({
                "tmdb_key_updated": tmdb_key_updated,
                "tvdb_key_updated": tvdb_key_updated,
                "tvdb_pin_updated": tvdb_pin_updated,
                "tvmaze_enabled": updated.settings.tvmaze_enabled,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tmdb/test",
    tag = "Settings",
    request_body = Option<TestTmdbBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "TMDB connection test succeeded", body = TmdbTestOutcome),
        (status = 503, description = "TMDB unreachable or invalid key", body = ErrorEnvelope)
    )
)]
async fn test_tmdb(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    body: Option<Json<Option<TestTmdbBody>>>,
) -> Result<Json<TmdbTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    let (override_key, override_url) = match body {
        Some(Json(Some(b))) => (b.api_key, b.base_url),
        _ => (None, None),
    };
    let res = state
        .runtime
        .settings
        .test_tmdb_with_url(override_key.as_deref(), override_url.as_deref())
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tvdb/test",
    tag = "Settings",
    request_body = Option<TestTvdbBody>,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "TVDB connection test succeeded", body = TvdbTestOutcome),
        (status = 503, description = "TVDB unreachable or invalid key", body = ErrorEnvelope)
    )
)]
async fn test_tvdb(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    body: Option<Json<Option<TestTvdbBody>>>,
) -> Result<Json<TvdbTestOutcome>, ApiError> {
    principal.require_permission("system.settings")?;
    let (key, pin, base_url) = match body {
        Some(Json(Some(b))) => (b.api_key, b.pin, b.base_url),
        _ => (None, None, None),
    };
    let res = state
        .runtime
        .settings
        .test_tvdb_with_url(key.as_deref(), pin.as_deref(), base_url.as_deref())
        .await?;
    Ok(Json(res))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/tvmaze/test",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "TVMaze connection test succeeded", body = TvMazeTestResponse))
)]
async fn test_tvmaze(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<Json<TvMazeTestResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    let res = state.runtime.settings.test_tvmaze().await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/settings/metadata/anime/sync-mappings",
    tag = "Settings",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 202, description = "Anime Fribb mapping sync job queued", body = AsyncJobAcceptedResponse))
)]
async fn trigger_anime_mapping_sync(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
) -> Result<(StatusCode, Json<AsyncJobAcceptedResponse>), ApiError> {
    principal.require_permission("system.settings")?;
    let enqueued = state
        .runtime
        .jobs
        .enqueue(EnqueueJobRequest {
            kind: JOB_ANIME_MAPPING_SYNC.to_string(),
            queue_class: QueueClass::ExternalApi,
            dedup_key: Some("anime_mapping_sync".to_string()),
            priority: 5,
            payload: json!({}),
            max_attempts: 2,
            created_by_user_id: Some(principal.user_id),
        })
        .await?;
    Ok((StatusCode::ACCEPTED, Json(enqueued.into())))
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct PlexAuthUsersQuery {
    pub discovery_token: Option<String>,
    pub machine_id: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct JellyfinAuthUsersQuery {
    pub media_server_id: Option<MediaServerId>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalServerUserResponse {
    pub external_id: String,
    pub username: String,
    pub email: Option<String>,
    pub thumb: Option<String>,
    pub is_owner: bool,
    pub is_admin: bool,
    pub disabled: bool,
    pub linked_user_id: Option<String>,
    pub linked_username: Option<String>,
    pub linked_roles: Vec<String>,
}

impl From<ExternalServerUserView> for ExternalServerUserResponse {
    fn from(v: ExternalServerUserView) -> Self {
        Self {
            external_id: v.external_id,
            username: v.username,
            email: v.email,
            thumb: v.thumb,
            is_owner: v.is_owner,
            is_admin: v.is_admin,
            disabled: v.disabled,
            linked_user_id: v.linked_user_id,
            linked_username: v.linked_username,
            linked_roles: v.linked_roles,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalLinkedUserResponse {
    pub provider: String,
    pub external_id: String,
    pub external_username: Option<String>,
    pub external_email: Option<String>,
    pub user_id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
    pub created_at: String,
}

impl From<ExternalLinkedUserView> for ExternalLinkedUserResponse {
    fn from(v: ExternalLinkedUserView) -> Self {
        Self {
            provider: v.provider,
            external_id: v.external_id,
            external_username: v.external_username,
            external_email: v.external_email,
            user_id: v.user_id,
            username: v.username,
            email: v.email,
            roles: v.roles,
            created_at: v.created_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MarqueeUserOptionResponse {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub roles: Vec<String>,
}

impl From<MarqueeUserOptionView> for MarqueeUserOptionResponse {
    fn from(v: MarqueeUserOptionView) -> Self {
        Self {
            id: v.id,
            username: v.username,
            email: v.email,
            roles: v.roles,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExternalAuthUsersResponse {
    pub server_users: Vec<ExternalServerUserResponse>,
    pub linked_users: Vec<ExternalLinkedUserResponse>,
    pub marquee_users: Vec<MarqueeUserOptionResponse>,
}

impl From<ExternalAuthUsersView> for ExternalAuthUsersResponse {
    fn from(v: ExternalAuthUsersView) -> Self {
        Self {
            server_users: v.server_users.into_iter().map(Into::into).collect(),
            linked_users: v.linked_users.into_iter().map(Into::into).collect(),
            marquee_users: v.marquee_users.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct GrantExternalUserBody {
    pub external_id: String,
    pub external_username: String,
    pub external_email: Option<String>,
    /// `"link"` or `"create"`
    pub mode: String,
    pub marquee_user_id: Option<String>,
    pub role: Option<String>,
}

#[utoipa::path(
    get,
    path = "/settings/auth/plex/users",
    tag = "Settings",
    params(PlexAuthUsersQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Discovered Plex server users and granted Marquee accounts", body = ExternalAuthUsersResponse))
)]
async fn list_plex_auth_users(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<PlexAuthUsersQuery>,
) -> Result<Json<ExternalAuthUsersResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state
        .runtime
        .external_auth
        .list_plex_auth_users(
            state.runtime.media_servers.plex_discovery(),
            &principal.user_id.to_string(),
            q.discovery_token.as_deref(),
            q.machine_id.as_deref(),
        )
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    get,
    path = "/settings/auth/jellyfin/users",
    tag = "Settings",
    params(JellyfinAuthUsersQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Discovered Jellyfin/Emby server users and granted Marquee accounts", body = ExternalAuthUsersResponse))
)]
async fn list_jellyfin_auth_users(
    State(state): State<Arc<ServerState>>,
    AuthUser(principal): AuthUser,
    Query(q): Query<JellyfinAuthUsersQuery>,
) -> Result<Json<ExternalAuthUsersResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    let res = state
        .runtime
        .external_auth
        .list_jellyfin_auth_users(q.media_server_id, &state.runtime.secret_key)
        .await?;
    Ok(Json(res.into()))
}

#[utoipa::path(
    post,
    path = "/settings/auth/providers/{provider}/users/grant",
    tag = "Settings",
    params(("provider" = String, Path, description = "External provider ('plex', 'jellyfin', or 'emby')")),
    request_body = GrantExternalUserBody,
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses((status = 200, description = "Granted external user identity link", body = ExternalLinkedUserResponse))
)]
async fn grant_external_auth_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path(provider): Path<String>,
    Json(body): Json<GrantExternalUserBody>,
) -> Result<Json<ExternalLinkedUserResponse>, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    if matches!(principal.auth_method, AuthMethod::ApiKey { .. }) {
        return Err(ApiError::from(marquee_core::CoreError::Forbidden(
            "API keys cannot grant external user access".to_string(),
        )));
    }
    let linked = state
        .runtime
        .external_auth
        .grant_external_user_access(
            &provider,
            GrantExternalUserInput {
                external_id: body.external_id,
                external_username: body.external_username,
                external_email: body.external_email,
                mode: body.mode,
                marquee_user_id: body.marquee_user_id,
                role: body.role,
            },
            Some(principal.user_id),
            ctx.audit_context(),
        )
        .await?;
    Ok(Json(linked.into()))
}

#[utoipa::path(
    delete,
    path = "/settings/auth/providers/{provider}/users/{external_id}",
    tag = "Settings",
    params(
        ("provider" = String, Path, description = "External provider ('plex', 'jellyfin', or 'emby')"),
        ("external_id" = String, Path, description = "External user ID / subject")
    ),
    security(("CookieAuth" = []), ("BearerAuth" = [])),
    responses((status = 204, description = "External user access revoked"))
)]
async fn revoke_external_auth_user(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    AuthUser(principal): AuthUser,
    Path((provider, external_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    principal.require_permission("system.settings")?;
    principal.require_permission("system.users")?;
    if matches!(principal.auth_method, AuthMethod::ApiKey { .. }) {
        return Err(ApiError::from(marquee_core::CoreError::Forbidden(
            "API keys cannot revoke external user access".to_string(),
        )));
    }
    state
        .runtime
        .external_auth
        .revoke_external_user_access(
            &provider,
            &external_id,
            Some(principal.user_id),
            ctx.audit_context(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(get_general, update_general))
        .routes(routes!(get_proxy_diagnostics))
        .routes(routes!(get_auth, update_auth))
        .routes(routes!(test_oidc_discovery))
        .routes(routes!(test_jellyfin_auth))
        .routes(routes!(list_plex_auth_users))
        .routes(routes!(list_jellyfin_auth_users))
        .routes(routes!(grant_external_auth_user))
        .routes(routes!(revoke_external_auth_user))
        .routes(routes!(get_automation, update_automation))
        .routes(routes!(get_metadata, update_metadata))
        .routes(routes!(test_tmdb))
        .routes(routes!(test_tvdb))
        .routes(routes!(test_tvmaze))
        .routes(routes!(trigger_anime_mapping_sync))
}
