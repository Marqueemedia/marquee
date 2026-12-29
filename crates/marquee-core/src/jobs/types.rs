//! Job queue contracts, DTOs, and progress reporting context for `jobs`.
//!
//! Owns `JobHandler`, `JobContext`, `EnqueueJobRequest`, `EnqueueJobResult`, `JobView`, and
//! `JobScheduleView`. Does *not* own job claiming/execution (`jobs::worker`), scheduling, or
//! handler registration (`jobs::mod` / `runtime`).
//! Invariants: `report_progress` throttles DB writes (250 ms) and guards updates by `state = running`
//! and `attempts` before emitting `DomainEvent::JobProgress`.

use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use marquee_db::entities::jobs;
use marquee_domain::{JobId, JobState, QueueClass, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::runtime::AppRuntime;

const PROGRESS_MIN_INTERVAL: StdDuration = StdDuration::from_millis(250);
const MAX_PROGRESS_MESSAGE_BYTES: usize = 2048;
const MAX_JOB_ERROR_BYTES: usize = 4096;

/// Truncates `s` to at most `max_bytes` on a UTF-8 character boundary.
pub(crate) fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Redacts secrets from a job error or summary string and caps its byte length.
pub(crate) fn redact_job_error(raw: &str) -> String {
    let clean = redact_secrets_in_text(raw);
    if clean.len() <= MAX_JOB_ERROR_BYTES {
        clean
    } else {
        let mut out = truncate_utf8_bytes(&clean, MAX_JOB_ERROR_BYTES).to_string();
        out.push_str("...[truncated]");
        out
    }
}

fn is_sensitive_json_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "password",
        "secret",
        "token",
        "api_key",
        "apikey",
        "authorization",
        "cookie",
        "passphrase",
        "private_key",
        "webhook_url",
        "dsn",
    ];
    NEEDLES.iter().any(|n| lower.contains(n))
}

/// Recursively redacts secrets from JSON values (`result_json`, dead-outbox payload previews).
/// Masks object values under sensitive key names to `"[REDACTED]"` and runs
/// `redact_secrets_in_text` on every string leaf.
pub(crate) fn redact_json_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets_in_text(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_json_value).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    if is_sensitive_json_key(&k) && !v.is_null() {
                        (k, Value::String("[REDACTED]".to_string()))
                    } else {
                        (k, redact_json_value(v))
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

#[derive(Debug, Clone)]
pub struct EnqueueJobRequest {
    pub kind: String,
    pub queue_class: QueueClass,
    pub dedup_key: Option<String>,
    pub priority: i32,
    pub payload: Value,
    pub max_attempts: i32,
    pub created_by_user_id: Option<UserId>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnqueueJobResult {
    pub job_id: JobId,
    pub kind: String,
    pub state: JobState,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobView {
    pub id: JobId,
    pub kind: String,
    pub queue_class: QueueClass,
    pub dedup_key: Option<String>,
    pub priority: i32,
    pub payload: Value,
    pub state: JobState,
    pub progress_current: i32,
    pub progress_total: i32,
    pub progress_message: Option<String>,
    pub result: Option<Value>,
    pub error_message: Option<String>,
    pub attempts: i32,
    pub max_attempts: i32,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobScheduleView {
    pub task_key: String,
    pub enabled: bool,
    pub interval_secs: i32,
    pub last_run_at: Option<DateTime<Utc>>,
    pub next_run_at: DateTime<Utc>,
    pub last_status: Option<String>,
    pub last_message: Option<String>,
    pub last_duration_ms: Option<i64>,
}

pub struct JobContext {
    pub job_id: JobId,
    pub kind: String,
    pub payload: Value,
    pub cancel: CancellationToken,
    pub runtime: Arc<AppRuntime>,
    pub(super) attempt: i32,
    pub(super) last_progress_emit: Arc<Mutex<Option<Instant>>>,
}

impl JobContext {
    pub async fn report_progress(
        &self,
        current: i32,
        total: i32,
        message: Option<String>,
    ) -> Result<(), CoreError> {
        let current = current.max(0);
        let total = total.max(0);
        let is_final = total > 0 && current >= total;
        let should_emit = {
            let mut guard = self
                .last_progress_emit
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            if is_final {
                *guard = Some(now);
                true
            } else {
                match *guard {
                    Some(prev) if now.duration_since(prev) < PROGRESS_MIN_INTERVAL => false,
                    _ => {
                        *guard = Some(now);
                        true
                    }
                }
            }
        };
        if !should_emit {
            return Ok(());
        }

        let message = message.map(|raw| {
            let redacted = redact_secrets_in_text(&raw);
            truncate_utf8_bytes(&redacted, MAX_PROGRESS_MESSAGE_BYTES).to_string()
        });
        let msg_clone = message.clone();
        let attempt = self.attempt;
        let rows_affected = self
            .runtime
            .db
            .write_tx_retry(|tx| {
                let msg = msg_clone.clone();
                let job_id = self.job_id.as_i64();
                Box::pin(async move {
                    let res = jobs::Entity::update_many()
                        .col_expr(jobs::Column::ProgressCurrent, Expr::value(current))
                        .col_expr(jobs::Column::ProgressTotal, Expr::value(total))
                        .col_expr(jobs::Column::ProgressMessage, Expr::value(msg))
                        .filter(jobs::Column::Id.eq(job_id))
                        .filter(jobs::Column::State.eq(JobState::Running.as_str()))
                        .filter(jobs::Column::Attempts.eq(attempt))
                        .exec(tx)
                        .await?;
                    Ok::<u64, CoreError>(res.rows_affected)
                })
            })
            .await?;

        if rows_affected > 0 {
            self.runtime.events.publish(DomainEvent::JobProgress {
                job_id: self.job_id,
                kind: self.kind.clone(),
                current,
                total,
                message,
            });
        }
        Ok(())
    }
}

#[async_trait]
pub trait JobHandler: Send + Sync {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error>;
}

pub(super) fn row_to_view(row: jobs::Model) -> Result<JobView, CoreError> {
    Ok(JobView {
        id: JobId::new(row.id),
        kind: row.kind,
        queue_class: row.queue_class.parse()?,
        dedup_key: row.dedup_key,
        priority: row.priority,
        payload: serde_json::from_str(&row.payload_json).unwrap_or(Value::Null),
        state: row.state.parse()?,
        progress_current: row.progress_current,
        progress_total: row.progress_total,
        progress_message: row.progress_message,
        result: row
            .result_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok()),
        error_message: row.error_message,
        attempts: row.attempts,
        max_attempts: row.max_attempts,
        created_at: row.created_at.with_timezone(&Utc),
        started_at: row.started_at.map(|dt| dt.with_timezone(&Utc)),
        finished_at: row.finished_at.map(|dt| dt.with_timezone(&Utc)),
    })
}
