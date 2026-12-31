//! Incremental & daily full-reconcile watch-activity sync across Plex, Jellyfin, Emby, and Silo.
//!
//! Owns [`RetentionService::sync_watch_activity`] and [`WatchActivitySyncJobHandler`].
//! Invariants: runs all media-server HTTP calls outside DB write transactions; matches external
//! GUIDs to local `media_items`/`episodes` and resolves provider account keys via
//! `ExternalAuthService::resolve_users_by_provider_identities`; marks failed/truncated servers
//! `last_sync_ok = false` without aborting sibling servers.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use marquee_db::entities::{
    episodes, media_external_ids, media_watch_state, media_watch_sync_cursors,
};
use marquee_domain::{MediaItemId, MediaServerType, UserId};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::media_servers::{WatchActivityItem, media_server_capabilities};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;
use crate::hooks::WatchCompletionEvent;
use crate::jobs::{JobContext, JobHandler};

use super::RetentionService;

pub const JOB_WATCH_ACTIVITY_SYNC: &str = "watch_activity_sync";
const FULL_RECONCILE_INTERVAL_HOURS: i64 = 24;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WatchSyncSummary {
    pub servers_polled: usize,
    pub servers_succeeded: usize,
    pub servers_failed: usize,
    pub records_upserted: usize,
}

fn provider_key_for_server_type(st: MediaServerType) -> &'static str {
    match st {
        MediaServerType::Plex => "plex",
        MediaServerType::Jellyfin | MediaServerType::Emby => "jellyfin",
        MediaServerType::Silo => "silo",
    }
}

fn canonical_issuer_for(st: MediaServerType, base_url: &str) -> Option<String> {
    match st {
        MediaServerType::Plex => None,
        MediaServerType::Jellyfin | MediaServerType::Emby | MediaServerType::Silo => {
            Some(crate::auth::normalize_provider_issuer(base_url))
        }
    }
}

impl RetentionService {
    /// Polls every enabled watch-capable media server, resolves GUIDs and user identities,
    /// upserts `media_watch_state`, and updates `media_watch_sync_cursors`.
    pub async fn sync_watch_activity(
        &self,
        cancel: CancellationToken,
    ) -> Result<WatchSyncSummary, CoreError> {
        let servers = self.media_servers.enabled_clients().await?;
        let mut summary = WatchSyncSummary::default();

        for (server_id, server_type, base_url, client) in servers {
            if cancel.is_cancelled() {
                break;
            }
            if !media_server_capabilities(server_type).supports_watch_activity {
                continue;
            }
            summary.servers_polled += 1;
            let source_key = format!("server:{server_id}");
            let now = Utc::now();

            let cursor = media_watch_sync_cursors::Entity::find_by_id(&source_key)
                .one(self.db.read().conn())
                .await?;
            let watermark = cursor.as_ref().and_then(|c| c.last_history_epoch);
            let needs_full_reconcile = cursor
                .as_ref()
                .and_then(|c| c.last_full_reconcile_at)
                .is_none_or(|t| now - t.to_utc() >= Duration::hours(FULL_RECONCILE_INTERVAL_HOURS));

            let fetch_res = client
                .fetch_watch_activity(watermark, needs_full_reconcile)
                .await;

            match fetch_res {
                Err(err) => {
                    summary.servers_failed += 1;
                    let msg = redact_secrets_in_text(&err.to_string());
                    let _ = self
                        .record_cursor_error(&source_key, watermark, &msg)
                        .await;
                }
                Ok(page) => {
                    let upserted = self
                        .persist_watch_page(
                            server_id,
                            server_type,
                            &base_url,
                            &source_key,
                            watermark,
                            page.max_history_epoch,
                            page.did_full_reconcile,
                            page.truncated,
                            page.items,
                        )
                        .await?;
                    summary.records_upserted += upserted;
                    if page.truncated {
                        summary.servers_failed += 1;
                    } else {
                        summary.servers_succeeded += 1;
                    }
                }
            }
        }

        Ok(summary)
    }

    async fn record_cursor_error(
        &self,
        source_key: &str,
        watermark: Option<i64>,
        err_msg: &str,
    ) -> Result<(), CoreError> {
        let sk = source_key.to_string();
        let msg = err_msg.chars().take(500).collect::<String>();
        let now = Utc::now().fixed_offset();
        self.db
            .write_tx_retry(|tx| {
                let sk = sk.clone();
                let msg = msg.clone();
                Box::pin(async move {
                    media_watch_sync_cursors::Entity::insert(
                        media_watch_sync_cursors::ActiveModel {
                            source_key: Set(sk),
                            last_history_epoch: Set(watermark),
                            last_full_reconcile_at: Set(None),
                            last_sync_at: Set(Some(now)),
                            last_sync_ok: Set(false),
                            last_error: Set(Some(msg)),
                        },
                    )
                    .on_conflict(
                        OnConflict::column(media_watch_sync_cursors::Column::SourceKey)
                            .update_columns([
                                media_watch_sync_cursors::Column::LastSyncAt,
                                media_watch_sync_cursors::Column::LastSyncOk,
                                media_watch_sync_cursors::Column::LastError,
                            ])
                            .to_owned(),
                    )
                    .exec_without_returning(tx)
                    .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_watch_page(
        &self,
        server_id: i64,
        server_type: MediaServerType,
        base_url: &str,
        source_key: &str,
        prev_watermark: Option<i64>,
        next_watermark: Option<i64>,
        did_full_reconcile: bool,
        truncated: bool,
        items: Vec<WatchActivityItem>,
    ) -> Result<usize, CoreError> {
        let subjects: Vec<String> = items
            .iter()
            .map(|i| i.external_account_key.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let provider = provider_key_for_server_type(server_type);
        let issuer = canonical_issuer_for(server_type, base_url);
        let user_map: HashMap<String, UserId> = self
            .external_auth
            .resolve_users_by_provider_identities(provider, issuer.as_deref(), &subjects)
            .await?;

        // Build GUID -> media_item_id maps from ReadDb before entering write_tx.
        let (tmdb_movie_ids, tvdb_ids, imdb_ids) = collect_guid_sets(&items);
        let (by_tmdb, by_tvdb, by_imdb) = self
            .load_media_id_maps(&tmdb_movie_ids, &tvdb_ids, &imdb_ids)
            .await?;

        let mut matched_media_ids: HashSet<i64> = HashSet::new();
        for it in &items {
            if let Some(mid) = resolve_media_item_id(it, &by_tmdb, &by_tvdb, &by_imdb) {
                matched_media_ids.insert(mid);
            }
        }
        let ep_map = self.load_episode_id_map(&matched_media_ids).await?;

        #[derive(Clone)]
        struct WatchUpsertRow {
            media_item_id: i64,
            episode_id: Option<i64>,
            scope_key: i64,
            user_id: Option<String>,
            external_account_key: String,
            play_count: i32,
            in_progress: bool,
            last_watched_at: Option<chrono::DateTime<chrono::FixedOffset>>,
        }

        let now = Utc::now().fixed_offset();
        // Pre-aggregate by (external_account_key, media_item_id, scope_key) so newest-first
        // history batches never overwrite last_watched_at backwards or wipe in_progress/play_count.
        let mut agg: HashMap<(String, i64, i64), WatchUpsertRow> = HashMap::new();
        for it in items {
            let Some(media_item_id) = resolve_media_item_id(&it, &by_tmdb, &by_tvdb, &by_imdb)
            else {
                continue;
            };
            let (ep_id, scope_key) = if it.media_type == "episode" {
                let Some(s) = it.season_number else { continue };
                let Some(e) = it.episode_number else { continue };
                let Some(&eid) = ep_map.get(&(media_item_id, s, e)) else {
                    continue;
                };
                (Some(eid), eid)
            } else {
                (None, 0)
            };
            let user_id_str = user_map
                .get(&it.external_account_key)
                .map(|uid| uid.to_string());
            let last_dt = it.last_watched_at.map(|d| d.fixed_offset());
            let key = (it.external_account_key.clone(), media_item_id, scope_key);
            let plays = it.play_count.max(0);
            agg.entry(key)
                .and_modify(|prev| {
                    prev.play_count = prev.play_count.max(plays);
                    prev.in_progress = prev.in_progress || it.in_progress;
                    prev.last_watched_at = match (prev.last_watched_at, last_dt) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if prev.user_id.is_none() {
                        prev.user_id = user_id_str.clone();
                    }
                })
                .or_insert(WatchUpsertRow {
                    media_item_id,
                    episode_id: ep_id,
                    scope_key,
                    user_id: user_id_str,
                    external_account_key: it.external_account_key,
                    play_count: plays,
                    in_progress: it.in_progress,
                    last_watched_at: last_dt,
                });
        }
        let to_upsert: Vec<WatchUpsertRow> = agg.into_values().collect();

        let sk = source_key.to_string();
        let effective_wm = if truncated {
            prev_watermark
        } else {
            next_watermark.or(prev_watermark)
        };
        let count = to_upsert.len();
        let emit_completions = prev_watermark.is_some() && !did_full_reconcile;

        let newly_completed: Vec<WatchCompletionEvent> = self
            .db
            .write_tx_retry(|tx| {
                let rows = to_upsert.clone();
                let sk = sk.clone();
                Box::pin(async move {
                    let media_ids: Vec<i64> = rows
                        .iter()
                        .map(|r| r.media_item_id)
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .collect();
                    let mut existing_map: HashMap<(String, i64, i64), media_watch_state::Model> =
                        HashMap::new();
                    for chunk in media_ids.chunks(400) {
                        for ex in media_watch_state::Entity::find()
                            .filter(media_watch_state::Column::ServerId.eq(server_id))
                            .filter(media_watch_state::Column::MediaItemId.is_in(chunk.to_vec()))
                            .all(tx)
                            .await?
                        {
                            existing_map.insert(
                                (
                                    ex.external_account_key.clone(),
                                    ex.media_item_id,
                                    ex.episode_scope_key,
                                ),
                                ex,
                            );
                        }
                    }

                    let mut completions = Vec::new();
                    for mut row in rows {
                        let prev_plays = existing_map
                            .get(&(
                                row.external_account_key.clone(),
                                row.media_item_id,
                                row.scope_key,
                            ))
                            .map_or(0, |ex| ex.play_count);
                        if let Some(ex) = existing_map.get(&(
                            row.external_account_key.clone(),
                            row.media_item_id,
                            row.scope_key,
                        )) {
                            row.play_count = row.play_count.max(ex.play_count);
                            row.in_progress = row.in_progress || ex.in_progress;
                            row.last_watched_at = match (ex.last_watched_at, row.last_watched_at) {
                                (Some(a), Some(b)) => Some(a.max(b)),
                                (a, b) => a.or(b),
                            };
                            if row.user_id.is_none() {
                                row.user_id = ex.user_id.clone();
                            }
                        }
                        if emit_completions && prev_plays == 0 && row.play_count > 0 {
                            completions.push(WatchCompletionEvent {
                                user_id: row.user_id.as_deref().and_then(|s| s.parse().ok()),
                                media_item_id: MediaItemId::new(row.media_item_id),
                                episode_id: row.episode_id,
                            });
                        }
                        media_watch_state::Entity::insert(media_watch_state::ActiveModel {
                            server_id: Set(server_id),
                            media_item_id: Set(row.media_item_id),
                            episode_id: Set(row.episode_id),
                            episode_scope_key: Set(row.scope_key),
                            user_id: Set(row.user_id),
                            external_account_key: Set(row.external_account_key),
                            play_count: Set(row.play_count),
                            in_progress: Set(row.in_progress),
                            last_watched_at: Set(row.last_watched_at),
                            updated_at: Set(now),
                            ..Default::default()
                        })
                        .on_conflict(
                            OnConflict::columns([
                                media_watch_state::Column::ServerId,
                                media_watch_state::Column::ExternalAccountKey,
                                media_watch_state::Column::MediaItemId,
                                media_watch_state::Column::EpisodeScopeKey,
                            ])
                            .update_columns([
                                media_watch_state::Column::UserId,
                                media_watch_state::Column::PlayCount,
                                media_watch_state::Column::InProgress,
                                media_watch_state::Column::LastWatchedAt,
                                media_watch_state::Column::UpdatedAt,
                            ])
                            .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await?;
                    }

                    let mut am = media_watch_sync_cursors::ActiveModel {
                        source_key: Set(sk),
                        last_history_epoch: Set(effective_wm),
                        last_full_reconcile_at: Set(did_full_reconcile.then_some(now)),
                        last_sync_at: Set(Some(now)),
                        last_sync_ok: Set(!truncated),
                        last_error: Set(truncated
                            .then(|| "Watch-activity response was truncated".to_string())),
                    };
                    let mut update_cols = vec![
                        media_watch_sync_cursors::Column::LastHistoryEpoch,
                        media_watch_sync_cursors::Column::LastSyncAt,
                        media_watch_sync_cursors::Column::LastSyncOk,
                        media_watch_sync_cursors::Column::LastError,
                    ];
                    if did_full_reconcile && !truncated {
                        update_cols.push(media_watch_sync_cursors::Column::LastFullReconcileAt);
                    } else {
                        am.last_full_reconcile_at = Set(None);
                    }
                    media_watch_sync_cursors::Entity::insert(am)
                        .on_conflict(
                            OnConflict::column(media_watch_sync_cursors::Column::SourceKey)
                                .update_columns(update_cols)
                                .to_owned(),
                        )
                        .exec_without_returning(tx)
                        .await?;
                    Ok::<_, CoreError>(completions)
                })
            })
            .await?;

        // Invoke WatchCompletionHook strictly outside the DB write transaction.
        if !newly_completed.is_empty()
            && let Some(ref hook) = self.watch_completion_hook
        {
            hook.on_watch_completions(&newly_completed).await;
        }

        Ok(count)
    }

    async fn load_media_id_maps(
        &self,
        tmdb_ids: &[String],
        tvdb_ids: &[String],
        imdb_ids: &[String],
    ) -> Result<
        (
            HashMap<String, i64>,
            HashMap<String, i64>,
            HashMap<String, i64>,
        ),
        CoreError,
    > {
        let conn = self.db.read().conn();
        let mut by_tmdb = HashMap::new();
        let mut by_tvdb = HashMap::new();
        let mut by_imdb = HashMap::new();

        for chunk in tmdb_ids.chunks(400) {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]),
                )
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                by_tmdb.insert(format!("{}:{}", r.provider, r.external_id), r.media_item_id);
            }
        }
        for chunk in tvdb_ids.chunks(400) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq("tvdb"))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                by_tvdb.insert(r.external_id, r.media_item_id);
            }
        }
        for chunk in imdb_ids.chunks(400) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq("imdb"))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                by_imdb.insert(r.external_id, r.media_item_id);
            }
        }
        Ok((by_tmdb, by_tvdb, by_imdb))
    }

    async fn load_episode_id_map(
        &self,
        media_item_ids: &HashSet<i64>,
    ) -> Result<HashMap<(i64, i32, i32), i64>, CoreError> {
        if media_item_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<i64> = media_item_ids.iter().copied().collect();
        let conn = self.db.read().conn();
        let mut out = HashMap::new();
        for chunk in ids.chunks(400) {
            let rows = episodes::Entity::find()
                .filter(episodes::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for e in rows {
                out.insert((e.media_item_id, e.season_number, e.episode_number), e.id);
            }
        }
        Ok(out)
    }
}

fn collect_guid_sets(items: &[WatchActivityItem]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut tmdb = HashSet::new();
    let mut tvdb = HashSet::new();
    let mut imdb = HashSet::new();
    for it in items {
        if let Some(id) = it.tmdb_id {
            tmdb.insert(id.to_string());
        }
        if let Some(id) = it.tvdb_id {
            tvdb.insert(id.to_string());
        }
        if let Some(ref id) = it.imdb_id {
            imdb.insert(id.clone());
        }
    }
    (
        tmdb.into_iter().collect(),
        tvdb.into_iter().collect(),
        imdb.into_iter().collect(),
    )
}

fn resolve_media_item_id(
    it: &WatchActivityItem,
    by_tmdb: &HashMap<String, i64>,
    by_tvdb: &HashMap<String, i64>,
    by_imdb: &HashMap<String, i64>,
) -> Option<i64> {
    if let Some(tid) = it.tmdb_id {
        let key = if it.media_type == "movie" {
            format!("tmdb_movie:{tid}")
        } else {
            format!("tmdb_tv:{tid}")
        };
        if let Some(&mid) = by_tmdb.get(&key) {
            return Some(mid);
        }
    }
    if let Some(vid) = it.tvdb_id
        && let Some(&mid) = by_tvdb.get(&vid.to_string())
    {
        return Some(mid);
    }
    if let Some(ref iid) = it.imdb_id
        && let Some(&mid) = by_imdb.get(iid)
    {
        return Some(mid);
    }
    None
}

pub struct WatchActivitySyncJobHandler;

#[async_trait]
impl JobHandler for WatchActivitySyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        let summary = ctx
            .runtime
            .retention
            .sync_watch_activity(ctx.cancel.clone())
            .await?;
        Ok(Some(json!({
            "summary": summary,
            "message": format!(
                "Synced watch activity from {}/{} server(s) ({} record(s))",
                summary.servers_succeeded, summary.servers_polled, summary.records_upserted
            ),
        })))
    }
}
