//! Lifecycle & Storage Retention HTTP routes (`/retention/*`).
//!
//! Owns `/api/v1/retention/*` handlers and `utoipa` DTOs delegating exclusively to
//! `RetentionService` and `marquee_domain::retention_presets`.
//! Does *not* own rule evaluation, disk probes, or watch-sync logic (`marquee-core::retention`).
//! Invariants: reads require `library.view` + `system.settings` (`RequireLibraryViewAndSystemSettings`)
//! and are strictly `ReadDb`; rule mutations require an interactive session holding `system.settings`
//! + `library.delete` (`SessionSystemSettingsAndLibraryDelete`) and emit audit log entries.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};

use marquee_core::{
    RetentionHistoryView, RetentionPreviewReport, RetentionRuleView, SafetyGateStatus,
    SaveRetentionRuleInput, WatchSyncCursorView,
};
use marquee_domain::{
    MediaItemId, RetentionMatchedCandidate, RetentionPresetSpec, RetentionRuleSpec,
    retention_presets,
};

use crate::error::{ApiError, ErrorEnvelope};
use crate::extractors::JsonObject;
use crate::middleware::{
    RequireLibraryViewAndSystemSettings, ServerState, SessionSystemSettingsAndLibraryDelete,
};
use crate::proxy::RequestContext;

#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionRuleResponse {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub dry_run: bool,
    pub priority: i32,
    pub rule: RetentionRuleSpec,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<RetentionRuleView> for RetentionRuleResponse {
    fn from(v: RetentionRuleView) -> Self {
        Self {
            id: v.id,
            name: v.name,
            enabled: v.enabled,
            dry_run: v.dry_run,
            priority: v.priority,
            rule: v.rule,
            created_at: v.created_at,
            updated_at: v.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SaveRetentionRuleBody {
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub dry_run: bool,
    #[serde(default)]
    pub priority: i32,
    pub rule: RetentionRuleSpec,
}

const fn default_true() -> bool {
    true
}

impl From<SaveRetentionRuleBody> for SaveRetentionRuleInput {
    fn from(b: SaveRetentionRuleBody) -> Self {
        Self {
            name: b.name,
            enabled: b.enabled,
            dry_run: b.dry_run,
            priority: b.priority,
            rule: b.rule,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SafetyGateStatusResponse {
    pub gate: String,
    pub passed: bool,
    pub detail: Option<String>,
}

impl From<SafetyGateStatus> for SafetyGateStatusResponse {
    fn from(g: SafetyGateStatus) -> Self {
        Self {
            gate: g.gate,
            passed: g.passed,
            detail: g.detail,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionPreviewResponse {
    pub rule_id: i64,
    pub rule_name: String,
    pub gates: Vec<SafetyGateStatusResponse>,
    pub halted_reason: Option<String>,
    pub candidates: Vec<RetentionMatchedCandidate>,
    pub skipped_active_stream: usize,
    pub skipped_in_progress: usize,
    pub skipped_seeding_protected: usize,
    pub skipped_hardlink_zero_reclaim: usize,
    pub total_reclaimable_bytes: u64,
}

impl From<RetentionPreviewReport> for RetentionPreviewResponse {
    fn from(r: RetentionPreviewReport) -> Self {
        Self {
            rule_id: r.rule_id,
            rule_name: r.rule_name,
            gates: r.gates.into_iter().map(Into::into).collect(),
            halted_reason: r.halted_reason,
            candidates: r.candidates,
            skipped_active_stream: r.skipped_active_stream,
            skipped_in_progress: r.skipped_in_progress,
            skipped_seeding_protected: r.skipped_seeding_protected,
            skipped_hardlink_zero_reclaim: r.skipped_hardlink_zero_reclaim,
            total_reclaimable_bytes: r.total_reclaimable_bytes,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionHistoryResponse {
    pub id: i64,
    pub rule_id: Option<i64>,
    pub rule_name: String,
    pub media_item_id: Option<MediaItemId>,
    pub title: String,
    pub media_type: String,
    pub action_kind: String,
    pub freed_bytes: i64,
    pub files_recycled: i32,
    pub details_json: String,
    pub executed_at: DateTime<Utc>,
}

impl From<RetentionHistoryView> for RetentionHistoryResponse {
    fn from(h: RetentionHistoryView) -> Self {
        Self {
            id: h.id,
            rule_id: h.rule_id,
            rule_name: h.rule_name,
            media_item_id: h.media_item_id,
            title: h.title,
            media_type: h.media_type,
            action_kind: h.action_kind,
            freed_bytes: h.freed_bytes,
            files_recycled: h.files_recycled,
            details_json: h.details_json,
            executed_at: h.executed_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WatchSyncCursorResponse {
    pub source_key: String,
    pub last_history_epoch: Option<i64>,
    pub last_full_reconcile_at: Option<DateTime<Utc>>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_sync_ok: bool,
    pub last_error: Option<String>,
}

impl From<WatchSyncCursorView> for WatchSyncCursorResponse {
    fn from(c: WatchSyncCursorView) -> Self {
        Self {
            source_key: c.source_key,
            last_history_epoch: c.last_history_epoch,
            last_full_reconcile_at: c.last_full_reconcile_at,
            last_sync_at: c.last_sync_at,
            last_sync_ok: c.last_sync_ok,
            last_error: c.last_error,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct RetentionHistoryQuery {
    pub limit: Option<u64>,
}

#[utoipa::path(
    get,
    path = "/retention/presets",
    tag = "Retention",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Built-in retention rule presets", body = [RetentionPresetSpec]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_presets(
    RequireLibraryViewAndSystemSettings(_principal): RequireLibraryViewAndSystemSettings,
) -> Json<Vec<RetentionPresetSpec>> {
    Json(retention_presets())
}

#[utoipa::path(
    get,
    path = "/retention/rules",
    tag = "Retention",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "List retention rules", body = [RetentionRuleResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_rules(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewAndSystemSettings(_principal): RequireLibraryViewAndSystemSettings,
) -> Result<Json<Vec<RetentionRuleResponse>>, ApiError> {
    let rules = state.runtime.retention.list_rules().await?;
    Ok(Json(rules.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    post,
    path = "/retention/rules",
    tag = "Retention",
    request_body = SaveRetentionRuleBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 201, description = "Retention rule created", body = RetentionRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 409, description = "Duplicate rule name", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn create_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettingsAndLibraryDelete(principal): SessionSystemSettingsAndLibraryDelete,
    JsonObject(body): JsonObject<SaveRetentionRuleBody>,
) -> Result<(StatusCode, Json<RetentionRuleResponse>), ApiError> {
    state
        .check_interactive_rate_limit("retention.create", principal.user_id)
        .await?;
    let created = state
        .runtime
        .retention
        .create_rule(&principal, body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "retention_rule.created",
            None,
            &ctx,
            json!({
                "rule_id": created.id,
                "name": created.name,
                "enabled": created.enabled,
                "dry_run": created.dry_run,
            }),
        )
        .await;
    Ok((StatusCode::CREATED, Json(created.into())))
}

#[utoipa::path(
    put,
    path = "/retention/rules/{id}",
    tag = "Retention",
    params(("id" = i64, Path, description = "Retention rule ID")),
    request_body = SaveRetentionRuleBody,
    security(("CookieAuth" = [])),
    responses(
        (status = 200, description = "Retention rule updated", body = RetentionRuleResponse),
        (status = 400, description = "Validation error", body = ErrorEnvelope),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 409, description = "Duplicate rule name", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn update_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettingsAndLibraryDelete(principal): SessionSystemSettingsAndLibraryDelete,
    Path(id): Path<i64>,
    JsonObject(body): JsonObject<SaveRetentionRuleBody>,
) -> Result<Json<RetentionRuleResponse>, ApiError> {
    state
        .check_interactive_rate_limit("retention.update", principal.user_id)
        .await?;
    let updated = state
        .runtime
        .retention
        .update_rule(&principal, id, body.into())
        .await?;
    state
        .record_audit(
            Some(principal.user_id),
            "retention_rule.updated",
            None,
            &ctx,
            json!({
                "rule_id": updated.id,
                "name": updated.name,
                "enabled": updated.enabled,
                "dry_run": updated.dry_run,
            }),
        )
        .await;
    Ok(Json(updated.into()))
}

#[utoipa::path(
    delete,
    path = "/retention/rules/{id}",
    tag = "Retention",
    params(("id" = i64, Path, description = "Retention rule ID")),
    security(("CookieAuth" = [])),
    responses(
        (status = 204, description = "Retention rule deleted"),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope),
        (status = 429, description = "Rate limit exceeded", body = ErrorEnvelope)
    )
)]
async fn delete_rule(
    State(state): State<Arc<ServerState>>,
    Extension(ctx): Extension<RequestContext>,
    SessionSystemSettingsAndLibraryDelete(principal): SessionSystemSettingsAndLibraryDelete,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    state
        .check_interactive_rate_limit("retention.delete", principal.user_id)
        .await?;
    state.runtime.retention.delete_rule(&principal, id).await?;
    state
        .record_audit(
            Some(principal.user_id),
            "retention_rule.deleted",
            None,
            &ctx,
            json!({ "rule_id": id }),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/retention/rules/{id}/preview",
    tag = "Retention",
    params(("id" = i64, Path, description = "Retention rule ID")),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Read-only dry-run preview with 5 safety gates", body = RetentionPreviewResponse),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope),
        (status = 404, description = "Not found", body = ErrorEnvelope)
    )
)]
async fn preview_rule(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewAndSystemSettings(_principal): RequireLibraryViewAndSystemSettings,
    Path(id): Path<i64>,
) -> Result<Json<RetentionPreviewResponse>, ApiError> {
    let report = state.runtime.retention.preview_rule(id).await?;
    Ok(Json(report.into()))
}

#[utoipa::path(
    get,
    path = "/retention/history",
    tag = "Retention",
    params(RetentionHistoryQuery),
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Recent retention execution history", body = [RetentionHistoryResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn list_history(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewAndSystemSettings(_principal): RequireLibraryViewAndSystemSettings,
    Query(query): Query<RetentionHistoryQuery>,
) -> Result<Json<Vec<RetentionHistoryResponse>>, ApiError> {
    let rows = state
        .runtime
        .retention
        .list_history(query.limit.unwrap_or(0))
        .await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
    get,
    path = "/retention/watch-sync/status",
    tag = "Retention",
    security(("CookieAuth" = []), ("BearerAuth" = []), ("ApiKeyAuth" = [])),
    responses(
        (status = 200, description = "Per-server watch-activity sync cursors and health", body = [WatchSyncCursorResponse]),
        (status = 401, description = "Unauthorized", body = ErrorEnvelope),
        (status = 403, description = "Forbidden", body = ErrorEnvelope)
    )
)]
async fn watch_sync_status(
    State(state): State<Arc<ServerState>>,
    RequireLibraryViewAndSystemSettings(_principal): RequireLibraryViewAndSystemSettings,
) -> Result<Json<Vec<WatchSyncCursorResponse>>, ApiError> {
    let rows = state.runtime.retention.list_watch_sync_status().await?;
    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

pub fn router() -> OpenApiRouter<Arc<ServerState>> {
    OpenApiRouter::new()
        .routes(routes!(list_presets))
        .routes(routes!(list_rules, create_rule))
        .routes(routes!(update_rule, delete_rule))
        .routes(routes!(preview_rule))
        .routes(routes!(list_history))
        .routes(routes!(watch_sync_status))
}
