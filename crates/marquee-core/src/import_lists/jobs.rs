//! Persistent background job handler for scheduled and on-demand import list syncs.
//!
//! Owns `ImportListSyncJobHandler`, dispatching `import_list_sync` (single list) and
//! `import_list_sync_all` (due lists) to `ImportListService`. Does *not* own sync matching
//! or remote fetching (`import_lists::sync`).
//! Invariant: forwards `ctx.cancel` for graceful job cancellation.

use async_trait::async_trait;
use marquee_domain::ImportListId;
use serde_json::{Value, json};

use crate::jobs::{JobContext, JobHandler};

/// Handles both `import_list_sync` (single list when `import_list_id` is present)
/// and `import_list_sync_all` (due-lists sweep).
pub struct ImportListSyncJobHandler;

#[async_trait]
impl JobHandler for ImportListSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(list_id) = ctx
            .payload
            .get("import_list_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok()))
        {
            let outcome = ctx
                .runtime
                .import_lists
                .sync_list(ImportListId::new(list_id), ctx.cancel.clone())
                .await?;
            return Ok(Some(serde_json::to_value(outcome)?));
        }

        let outcomes = ctx
            .runtime
            .import_lists
            .sync_due_lists(ctx.cancel.clone())
            .await?;
        Ok(Some(json!({
            "lists_synced": outcomes.len(),
            "outcomes": outcomes,
        })))
    }
}
