//! Integration test suite for the `/api/v3/*` Radarr/Sonarr ecosystem compatibility bridge.
//!
//! Shared server boot and HTTP helper live here; tests are split into `core_parity`
//! and `ecosystem_and_rbac`.

mod audit_hardening;
mod autobrr_and_unpackerr;
mod core_parity;
mod ecosystem_and_rbac;
mod nzb360_parity;
mod slice4_collections_quality;
mod slice4_hardening;
mod slice4_media_hardening;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

use marquee_core::{
    AppRuntime, CreateLibraryInput, CreateRoutingRuleInput, ImportFileRequest, ImportMode,
    UpsertEpisodeInput, UpsertSeasonInput,
};
use marquee_domain::routing::RoutingConditions;
use marquee_domain::{
    ImportConflictPolicy, JobId, MediaType, MinimumAvailability, MonitorPreset, RoutingMode,
    ScanProfileMode, VersionTargetId,
};
use marquee_server::ProxyConfig;

use crate::common::{boot_admin_env, send_json};

pub(super) async fn boot_arr_env() -> (TempDir, Arc<AppRuntime>, axum::Router, String) {
    let (dir, runtime, app, _admin, api_key) =
        boot_admin_env("arr_v3_ecosystem.sqlite", ProxyConfig::default()).await;
    (dir, runtime, app, api_key)
}

pub(super) async fn arr_req(
    app: &axum::Router,
    method: Method,
    uri: &str,
    api_key: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    send_json(app, method, uri, api_key, body).await
}

