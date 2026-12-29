//! Background job handler for `plex_watchlist_sync` (scheduled all-users and per-user sync).
//!
//! Owns `PlexWatchlistSyncJobHandler`, routing optional `payload.user_id` triggers to
//! `WatchlistService::sync_plex_watchlist_for_user` or full sweeps to `sync_all_plex_watchlists`.
//! Does *not* own Plex Discover sync logic (`watchlist::plex_sync`) or MDBList sync (`watchlist::mdblist_sync`).
//! Invariants: propagates `ctx.cancel` during all-user sweeps and serializes structured sync reports.

use async_trait::async_trait;
use marquee_domain::UserId;
use serde_json::Value;

use crate::jobs::{JobContext, JobHandler};

/// Background job handler for `plex_watchlist_sync` (both scheduled all-users sync and
/// on-demand single-user sync when `payload.user_id` is present).
pub struct PlexWatchlistSyncJobHandler;

#[async_trait]
impl JobHandler for PlexWatchlistSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(raw_uid) = ctx.payload.get("user_id").and_then(Value::as_str) {
            let user_id: UserId = raw_uid
                .parse()
                .map_err(|e| anyhow::anyhow!("Invalid user_id in plex_watchlist_sync payload: {e}"))?;
            let summary = ctx
                .runtime
                .watchlist
                .sync_plex_watchlist_for_user_with_cancel(user_id, &ctx.cancel)
                .await?;
            return Ok(Some(serde_json::to_value(summary)?));
        }

        let summary = ctx
            .runtime
            .watchlist
            .sync_all_plex_watchlists(&ctx.cancel)
            .await?;
        Ok(Some(serde_json::to_value(summary)?))
    }
}
