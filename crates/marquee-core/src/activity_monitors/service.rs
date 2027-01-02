//! CRUD, status discovery, and connectivity testing for [`ActivityMonitorService`].
//!
//! Owns `list`, `get`, `status`, `has_enabled_monitor`, `create`, `update`, `delete`,
//! `test_connection`, and `test_unsaved`. Does *not* own live stream/history proxying (`live.rs`).
//! Invariants: `list`/`get`/`status`/`has_enabled_monitor` use `ReadDb` only; origin changes
//! require a fresh `api_token` (prevents SSRF credential exfiltration); outbound HTTP checks
//! run outside DB write transactions; duplicate names map to `CoreError::Conflict`.

use std::str::FromStr;

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use secrecy::ExposeSecret;
use url::Url;

use marquee_db::PgLockExt;
use marquee_db::entities::activity_monitors;
use marquee_domain::{ActivityMonitorId, ActivityMonitorType};
use marquee_integrations::activity_monitors::{
    MonitorConnectionInfo, MonitorConnectionTestResult, activity_monitor_capabilities,
    build_activity_monitor_client,
};
use marquee_integrations::http::{
    redact_secrets_in_text, reject_cloud_metadata_url, same_url_origin, validate_base_url,
};

use crate::error::{CoreError, is_unique_violation};

use super::ActivityMonitorService;
use super::types::{
    ActivityMonitorStatusItem, ActivityMonitorView, ActivityStatusView, SaveActivityMonitorInput,
    aad_activity_monitor_token,
};

const MAX_NAME_CHARS: usize = 128;
const MAX_URL_LEN: usize = 512;
const MAX_LAST_ERROR_CHARS: usize = 512;

fn truncate_chars(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max).collect()
    }
}

fn validate_name(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NAME_CHARS {
        return Err(CoreError::validation(
            format!("Monitor name must be between 1 and {MAX_NAME_CHARS} characters"),
            Some("name"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_monitor_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN {
        return Err(CoreError::validation(
            format!("Monitor base URL must be between 1 and {MAX_URL_LEN} characters"),
            Some("base_url"),
        ));
    }
    let normalized = validate_base_url(trimmed, trimmed)
        .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;
    reject_cloud_metadata_url(&normalized)
        .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;
    let final_url = normalized.trim_end_matches('/').to_string();
    // Enforce VARCHAR(512) limit after percent-encoding/punycode normalization so SQLite & PG match.
    if final_url.chars().count() > MAX_URL_LEN {
        return Err(CoreError::validation(
            format!("Normalized monitor base URL must not exceed {MAX_URL_LEN} characters"),
            Some("base_url"),
        ));
    }
    Ok(final_url)
}

fn same_url_origin_and_path(a: &str, b: &str) -> bool {
    if !same_url_origin(a, b) {
        return false;
    }
    let (Ok(ua), Ok(ub)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    ua.path().trim_end_matches('/') == ub.path().trim_end_matches('/')
}

fn requires_fresh_token(
    saved: &activity_monitors::Model,
    new_base_url: &str,
    new_monitor_type: ActivityMonitorType,
    new_allow_insecure_tls: bool,
) -> bool {
    !same_url_origin_and_path(&saved.base_url, new_base_url)
        || (!saved.allow_insecure_tls && new_allow_insecure_tls)
        || saved.monitor_type != new_monitor_type.as_str()
}

fn model_to_view(row: activity_monitors::Model) -> Result<ActivityMonitorView, CoreError> {
    let monitor_type = ActivityMonitorType::from_str(&row.monitor_type).map_err(|_| {
        CoreError::validation(
            format!("Unsupported activity monitor type '{}'", row.monitor_type),
            Some("monitor_type"),
        )
    })?;
    Ok(ActivityMonitorView {
        id: ActivityMonitorId::new(row.id),
        name: row.name,
        monitor_type,
        capabilities: activity_monitor_capabilities(monitor_type),
        base_url: row.base_url,
        has_api_token: !row.api_token_enc.trim().is_empty(),
        allow_insecure_tls: row.allow_insecure_tls,
        enabled: row.enabled,
        server_name: row.server_name,
        server_version: row.server_version,
        last_status: row.last_status,
        last_error: row.last_error,
        last_checked_at: row.last_checked_at.map(|dt| dt.with_timezone(&Utc)),
        created_at: row.created_at.with_timezone(&Utc),
        updated_at: row.updated_at.with_timezone(&Utc),
    })
}

impl ActivityMonitorService {
    /// Lists all configured activity monitors ordered by name (`ReadDb`-only).
    pub async fn list(&self) -> Result<Vec<ActivityMonitorView>, CoreError> {
        let rows = activity_monitors::Entity::find()
            .order_by_asc(activity_monitors::Column::Name)
            .order_by_asc(activity_monitors::Column::Id)
            .all(self.db.read().conn())
            .await?;
        rows.into_iter().map(model_to_view).collect()
    }

    /// Loads a single activity monitor by ID (`ReadDb`-only).
    pub async fn get(&self, id: ActivityMonitorId) -> Result<ActivityMonitorView, CoreError> {
        let row = activity_monitors::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Activity monitor {id} not found")))?;
        model_to_view(row)
    }

    /// Returns lightweight enabled monitor metadata for context-aware UI navigation (`ReadDb`-only).
    pub async fn status(&self) -> Result<ActivityStatusView, CoreError> {
        let rows = activity_monitors::Entity::find()
            .filter(activity_monitors::Column::Enabled.eq(true))
            .order_by_asc(activity_monitors::Column::Name)
            .order_by_asc(activity_monitors::Column::Id)
            .all(self.db.read().conn())
            .await?;
        let mut monitors = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(monitor_type) = ActivityMonitorType::from_str(&row.monitor_type) {
                monitors.push(ActivityMonitorStatusItem {
                    id: ActivityMonitorId::new(row.id),
                    name: row.name,
                    monitor_type,
                    capabilities: activity_monitor_capabilities(monitor_type),
                    server_name: row.server_name,
                    last_status: row.last_status,
                });
            }
        }
        let monitor_count = monitors.len() as u64;
        Ok(ActivityStatusView {
            enabled: monitor_count > 0,
            monitor_count,
            monitors,
        })
    }

    /// Returns `true` when at least one Tracearr or Tautulli monitor is enabled (`ReadDb`-only).
    pub async fn has_enabled_monitor(&self) -> Result<bool, CoreError> {
        let count = activity_monitors::Entity::find()
            .filter(activity_monitors::Column::Enabled.eq(true))
            .count(self.db.read().conn())
            .await?;
        Ok(count > 0)
    }

    /// Creates a new activity monitor with per-row AAD-encrypted API token.
    pub async fn create(
        &self,
        input: SaveActivityMonitorInput,
    ) -> Result<ActivityMonitorView, CoreError> {
        let name = validate_name(&input.name)?;
        let base_url = validate_monitor_url(&input.base_url)?;
        let raw_token = input
            .api_token
            .as_ref()
            .map(|s| s.expose_secret().trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CoreError::validation("API token is required", Some("api_token")))?;
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let raw_token = raw_token.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    let inserted = activity_monitors::ActiveModel {
                        name: Set(name.clone()),
                        monitor_type: Set(input.monitor_type.as_str().to_string()),
                        base_url: Set(base_url),
                        api_token_enc: Set(String::new()),
                        allow_insecure_tls: Set(input.allow_insecure_tls),
                        enabled: Set(input.enabled),
                        created_at: Set(now),
                        updated_at: Set(now),
                        ..Default::default()
                    }
                    .insert(tx)
                    .await
                    .map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Activity monitor '{name}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })?;

                    let aad = aad_activity_monitor_token(inserted.id);
                    let enc = secret_key.encrypt_with_aad(&raw_token, &aad)?;
                    let mut am: activity_monitors::ActiveModel = inserted.into();
                    am.api_token_enc = Set(enc);
                    Ok::<_, CoreError>(am.update(tx).await?)
                })
            })
            .await?;
        self.invalidate_summary_cache().await;
        if let Ok(st) = self.status().await {
            self.emit_activity_updated_force(0, 0, 0, st.monitor_count);
        }
        model_to_view(saved)
    }

    /// Updates an existing activity monitor. Rejects origin changes when `api_token` is omitted
    /// so saved credentials can never be redirected to a different host.
    pub async fn update(
        &self,
        id: ActivityMonitorId,
        input: SaveActivityMonitorInput,
    ) -> Result<ActivityMonitorView, CoreError> {
        let name = validate_name(&input.name)?;
        let base_url = validate_monitor_url(&input.base_url)?;
        let provided_token = input
            .api_token
            .as_ref()
            .map(|s| s.expose_secret().trim().to_string())
            .filter(|s| !s.is_empty());
        let now = Utc::now().fixed_offset();
        let secret_key = self.secret_key.clone();

        let saved = self
            .db
            .write_tx_retry(|tx| {
                let name = name.clone();
                let base_url = base_url.clone();
                let provided_token = provided_token.clone();
                let secret_key = secret_key.clone();
                Box::pin(async move {
                    let Some(existing) = activity_monitors::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Err(CoreError::NotFound(format!(
                            "Activity monitor {id} not found"
                        )));
                    };
                    if provided_token.is_none()
                        && requires_fresh_token(
                            &existing,
                            &base_url,
                            input.monitor_type,
                            input.allow_insecure_tls,
                        )
                    {
                        return Err(CoreError::validation(
                            "Changing server URL, provider type, or enabling insecure TLS requires supplying a new API token",
                            Some("api_token"),
                        ));
                    }
                    let conn_changed = existing.base_url != base_url
                        || existing.monitor_type != input.monitor_type.as_str()
                        || existing.allow_insecure_tls != input.allow_insecure_tls
                        || provided_token.is_some();
                    let mut am: activity_monitors::ActiveModel = existing.into();
                    am.name = Set(name.clone());
                    am.monitor_type = Set(input.monitor_type.as_str().to_string());
                    am.base_url = Set(base_url);
                    am.allow_insecure_tls = Set(input.allow_insecure_tls);
                    am.enabled = Set(input.enabled);
                    am.updated_at = Set(now);
                    if conn_changed {
                        am.server_name = Set(None);
                        am.server_version = Set(None);
                        am.last_status = Set(None);
                        am.last_error = Set(None);
                        am.last_checked_at = Set(None);
                    }
                    if let Some(tok) = provided_token {
                        let aad = aad_activity_monitor_token(id.as_i64());
                        am.api_token_enc = Set(secret_key.encrypt_with_aad(&tok, &aad)?);
                    }
                    am.update(tx).await.map_err(|e| {
                        if is_unique_violation(&e) {
                            CoreError::Conflict(format!("Activity monitor '{name}' already exists"))
                        } else {
                            CoreError::from(e)
                        }
                    })
                })
            })
            .await?;
        self.invalidate_summary_cache().await;
        if let Ok(st) = self.status().await {
            self.emit_activity_updated_force(0, 0, 0, st.monitor_count);
        }
        model_to_view(saved)
    }

    /// Deletes an activity monitor by ID.
    pub async fn delete(&self, id: ActivityMonitorId) -> Result<(), CoreError> {
        let res = self
            .db
            .write_tx_retry(|tx| {
                Box::pin(async move {
                    activity_monitors::Entity::delete_by_id(id.as_i64())
                        .exec(tx)
                        .await
                        .map_err(CoreError::from)
                })
            })
            .await?;
        if res.rows_affected == 0 {
            return Err(CoreError::NotFound(format!(
                "Activity monitor {id} not found"
            )));
        }
        self.invalidate_summary_cache().await;
        if let Ok(st) = self.status().await {
            self.emit_activity_updated_force(0, 0, 0, st.monitor_count);
        }
        Ok(())
    }

    /// Tests connectivity for a saved monitor and records `last_status`, `last_error`,
    /// `server_name`, `server_version`, and `last_checked_at` outside the HTTP call.
    pub async fn test_connection(
        &self,
        id: ActivityMonitorId,
    ) -> Result<MonitorConnectionTestResult, CoreError> {
        let row = activity_monitors::Entity::find_by_id(id.as_i64())
            .one(self.db.read().conn())
            .await?
            .ok_or_else(|| CoreError::NotFound(format!("Activity monitor {id} not found")))?;
        let conn = self.row_to_conn(&row)?;
        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            conn,
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;

        let now = Utc::now().fixed_offset();
        match client.test_connection().await {
            Ok(res) => {
                let sname = truncate_chars(&res.server_name, 255);
                let sver = truncate_chars(&res.server_version, 64);
                let _ = self
                    .db
                    .write_tx_retry(|tx| {
                        let sname = sname.clone();
                        let sver = sver.clone();
                        Box::pin(async move {
                            if let Some(current) =
                                activity_monitors::Entity::find_by_id(id.as_i64())
                                    .lock_exclusive_pg(tx)
                                    .one(tx)
                                    .await?
                            {
                                let mut am: activity_monitors::ActiveModel = current.into();
                                am.server_name = Set(Some(sname));
                                am.server_version = Set(Some(sver));
                                am.last_status = Set(Some("ok".to_string()));
                                am.last_error = Set(None);
                                am.last_checked_at = Set(Some(now));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
                Ok(res)
            }
            Err(err) => {
                let clean = truncate_chars(
                    &redact_secrets_in_text(&err.to_string()),
                    MAX_LAST_ERROR_CHARS,
                );
                let _ = self
                    .db
                    .write_tx_retry(|tx| {
                        let clean = clean.clone();
                        Box::pin(async move {
                            if let Some(current) =
                                activity_monitors::Entity::find_by_id(id.as_i64())
                                    .lock_exclusive_pg(tx)
                                    .one(tx)
                                    .await?
                            {
                                let mut am: activity_monitors::ActiveModel = current.into();
                                am.last_status = Set(Some("error".to_string()));
                                am.last_error = Set(Some(clean));
                                am.last_checked_at = Set(Some(now));
                                am.updated_at = Set(now);
                                am.update(tx).await?;
                            }
                            Ok::<_, CoreError>(())
                        })
                    })
                    .await;
                Err(CoreError::External(clean))
            }
        }
    }

    /// Tests unsaved monitor settings without mutating the database. Reuses stored token only
    /// when `existing_id` is supplied and `base_url` matches the saved origin.
    pub async fn test_unsaved(
        &self,
        existing_id: Option<ActivityMonitorId>,
        input: SaveActivityMonitorInput,
    ) -> Result<MonitorConnectionTestResult, CoreError> {
        let base_url = validate_monitor_url(&input.base_url)?;
        let provided_token = input
            .api_token
            .filter(|s| !s.expose_secret().trim().is_empty());

        let api_token = if let Some(tok) = provided_token {
            tok
        } else if let Some(eid) = existing_id {
            let saved = activity_monitors::Entity::find_by_id(eid.as_i64())
                .one(self.db.read().conn())
                .await?
                .ok_or_else(|| CoreError::NotFound(format!("Activity monitor {eid} not found")))?;
            if requires_fresh_token(
                &saved,
                &base_url,
                input.monitor_type,
                input.allow_insecure_tls,
            ) {
                return Err(CoreError::validation(
                    "Changing server URL, provider type, or enabling insecure TLS requires supplying a new API token",
                    Some("api_token"),
                ));
            }
            self.decrypt_token(saved.id, &saved.api_token_enc)?
        } else {
            return Err(CoreError::validation("API token is required", Some("api_token")));
        };

        let client = build_activity_monitor_client(
            self.http.clone(),
            self.http_resilience.clone(),
            MonitorConnectionInfo {
                monitor_type: input.monitor_type,
                base_url,
                api_token,
                allow_insecure_tls: input.allow_insecure_tls,
            },
        )
        .map_err(|e| CoreError::validation(e.to_string(), Some("base_url")))?;
        client
            .test_connection()
            .await
            .map_err(|e| CoreError::External(redact_secrets_in_text(&e.to_string())))
    }
}
