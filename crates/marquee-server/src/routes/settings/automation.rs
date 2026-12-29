//! Automation cadence and cleanup settings HTTP routes (`/settings/automation`).
//!
//! Delegates RSS sync, search cadence, CDH, and retention settings persistence to `marquee-core::settings`
//! and records an audit event on update.
//! Invariants: all endpoints require `AuthUser` with `system.settings`.

use std::fmt;
use std::sync::Arc;

use axum::{Extension, Json, extract::State};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{AutomationSettings, AutomationSettingsView, UpdateAutomationSettingsInput};

use super::default_true_dto;
use crate::error::ApiError;
use crate::extractors::JsonObject;
use crate::middleware::{RequireSystemSettings, ServerState};
use crate::proxy::RequestContext;

fn default_max_stalled_mins_dto() -> i32 {
    180
}

fn default_max_metadata_mins_dto() -> i32 {
    60
}

fn default_stalled_max_progress_pct_dto() -> i32 {
    95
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

fn default_dead_tracker_grace_mins_dto() -> i32 {
    30
}

#[derive(Debug, Serialize, ToSchema)]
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
    #[serde(default)]
    pub min_download_speed_kbps: i32,
    #[serde(default)]
    pub max_download_eta_hours: i32,
    #[serde(default = "default_stalled_max_progress_pct_dto")]
    pub stalled_max_progress_pct: i32,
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
    #[serde(default = "default_true_dto")]
    pub reap_dead_tracker_seeds: bool,
    #[serde(default = "default_dead_tracker_grace_mins_dto")]
    pub dead_tracker_grace_mins: i32,
    #[serde(default = "default_protocol_preference_dto")]
    pub protocol_preference: String,
    #[serde(default)]
    pub propers_repacks_policy: marquee_domain::PropersRepacksPolicy,
    #[serde(default = "default_true_dto")]
    pub broadcast_pre_air_guard_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub warn_on_copy_fallback: bool,
    #[serde(default)]
    pub cross_seed_webhook_url: Option<String>,
    #[serde(default)]
    pub cross_seed_allow_insecure_tls: bool,
    #[serde(default)]
    pub has_cross_seed_api_key: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateAutomationSettingsBody {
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
    #[serde(default)]
    pub min_download_speed_kbps: i32,
    #[serde(default)]
    pub max_download_eta_hours: i32,
    #[serde(default = "default_stalled_max_progress_pct_dto")]
    pub stalled_max_progress_pct: i32,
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
    #[serde(default = "default_true_dto")]
    pub reap_dead_tracker_seeds: bool,
    #[serde(default = "default_dead_tracker_grace_mins_dto")]
    pub dead_tracker_grace_mins: i32,
    #[serde(default = "default_protocol_preference_dto")]
    pub protocol_preference: String,
    #[serde(default)]
    pub propers_repacks_policy: marquee_domain::PropersRepacksPolicy,
    #[serde(default = "default_true_dto")]
    pub broadcast_pre_air_guard_enabled: bool,
    #[serde(default = "default_true_dto")]
    pub warn_on_copy_fallback: bool,
    #[serde(default)]
    pub cross_seed_webhook_url: Option<String>,
    #[serde(default)]
    pub cross_seed_allow_insecure_tls: bool,
    /// Optional secret update on PUT (`None` preserves existing, `Some("")` clears).
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub cross_seed_api_key: Option<SecretString>,
}

impl fmt::Debug for UpdateAutomationSettingsBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateAutomationSettingsBody")
            .field("rss_sync_interval_minutes", &self.rss_sync_interval_minutes)
            .field("max_concurrent_downloads", &self.max_concurrent_downloads)
            .field("cross_seed_webhook_url", &self.cross_seed_webhook_url)
            .field(
                "cross_seed_api_key",
                &self.cross_seed_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .finish_non_exhaustive()
    }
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
            min_download_speed_kbps: s.min_download_speed_kbps,
            max_download_eta_hours: s.max_download_eta_hours,
            stalled_max_progress_pct: s.stalled_max_progress_pct,
            sweep_batch_size: s.sweep_batch_size,
            sweep_cooldown_hours: s.sweep_cooldown_hours,
            max_auto_grabs_per_hour: s.max_auto_grabs_per_hour,
            default_seed_ratio_limit: s.default_seed_ratio_limit,
            default_seed_time_limit_mins: s.default_seed_time_limit_mins,
            reap_dead_tracker_seeds: s.reap_dead_tracker_seeds,
            dead_tracker_grace_mins: s.dead_tracker_grace_mins,
            protocol_preference: s.protocol_preference,
            propers_repacks_policy: s.propers_repacks_policy,
            broadcast_pre_air_guard_enabled: s.broadcast_pre_air_guard_enabled,
            warn_on_copy_fallback: s.warn_on_copy_fallback,
            cross_seed_webhook_url: s.cross_seed_webhook_url,
            cross_seed_allow_insecure_tls: s.cross_seed_allow_insecure_tls,
            has_cross_seed_api_key: v.has_cross_seed_api_key,
        }
    }
}

impl From<UpdateAutomationSettingsBody> for UpdateAutomationSettingsInput {
    fn from(s: UpdateAutomationSettingsBody) -> Self {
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
                min_download_speed_kbps: s.min_download_speed_kbps,
                max_download_eta_hours: s.max_download_eta_hours,
                stalled_max_progress_pct: s.stalled_max_progress_pct,
                sweep_batch_size: s.sweep_batch_size,
                sweep_cooldown_hours: s.sweep_cooldown_hours,
                max_auto_grabs_per_hour: s.max_auto_grabs_per_hour,
                default_seed_ratio_limit: s.default_seed_ratio_limit,
                default_seed_time_limit_mins: s.default_seed_time_limit_mins,
                reap_dead_tracker_seeds: s.reap_dead_tracker_seeds,
                dead_tracker_grace_mins: s.dead_tracker_grace_mins,
                protocol_preference: s.protocol_preference,
                propers_repacks_policy: s.propers_repacks_policy,
                broadcast_pre_air_guard_enabled: s.broadcast_pre_air_guard_enabled,
                warn_on_copy_fallback: s.warn_on_copy_fallback,
                cross_seed_webhook_url: s.cross_seed_webhook_url,
                cross_seed_allow_insecure_tls: s.cross_seed_allow_insecure_tls,
            },
            cross_seed_api_key: s.cross_seed_api_key,
        }
    }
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
    RequireSystemSettings(_principal): RequireSystemSettings,
) -> Result<Json<AutomationSettingsDto>, ApiError> {
    let cfg = state.runtime.settings.get_automation_view().await?;
    Ok(Json(cfg.into()))
}

#[utoipa::path(
    put,
    path = "/settings/automation",
    tag = "Settings",
    request_body = UpdateAutomationSettingsBody,
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses((status = 200, description = "Automation settings updated", body = AutomationSettingsDto))
)]
async fn update_automation(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    RequireSystemSettings(principal): RequireSystemSettings,
    JsonObject(body): JsonObject<UpdateAutomationSettingsBody>,
) -> Result<Json<AutomationSettingsDto>, ApiError> {
    let cross_seed_key_updated = body.cross_seed_api_key.is_some();
    let updated = state
        .runtime
        .settings
        .update_automation_with_secrets(body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "settings.automation_updated",
            None,
            &ctx,
            json!({
                "cross_seed_webhook_url": updated.settings.cross_seed_webhook_url,
                "cross_seed_allow_insecure_tls": updated.settings.cross_seed_allow_insecure_tls,
                "cross_seed_api_key_updated": cross_seed_key_updated,
                "auto_search_on_add": updated.settings.auto_search_on_add,
                "auto_blocklist_on_failure": updated.settings.auto_blocklist_on_failure,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

pub(super) fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new().routes(routes!(get_automation, update_automation))
}
