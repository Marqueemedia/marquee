//! Personal Trakt Watchlist synchronization, poster enrichment, and scheduled job handler.
//!
//! Owns `sync_all_trakt_watchlists`, `sync_trakt_watchlist_for_user`, and `TraktWatchlistSyncJobHandler`.
//! Does *not* own OAuth Device Code linking or token refresh (`watchlist::trakt::link`).
//! Invariant: fetches remote Trakt items and TMDB posters outside DB write transactions; delegates
//! active-user filtering to `IamService` and local catalog poster lookup to `catalog::load_known_catalog_posters`.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use async_trait::async_trait;
use chrono::Utc;
use marquee_db::{
    acquire_tx_advisory_locks,
    entities::{user_watchlist_items, user_watchlist_links},
};
use marquee_domain::{MediaType, RequestSource, UserId, WatchlistSource};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{TraktApiError, TraktItem};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{
    MAX_IMDB_LOOKUPS_PER_SYNC, MAX_POSTER_LOOKUPS_PER_SYNC, PROVIDER_TRAKT,
    TRAKT_WATCHLIST_MAX_ITEMS, TRAKT_WATCHLIST_MAX_PAGES, TRAKT_WATCHLIST_PAGE_SIZE,
    TraktLinkMetadata, TraktWatchlistSyncBatchResult, TraktWatchlistSyncUserResult,
};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;
use crate::jobs::{JobContext, JobHandler};
use crate::watchlist::WatchlistService;
use crate::watchlist::auto_request::AutoRequestCandidate;

impl WatchlistService {
    pub async fn sync_all_trakt_watchlists(
        &self,
        cancel: CancellationToken,
    ) -> Result<TraktWatchlistSyncBatchResult, CoreError> {
        let conn = self.db.read().conn();
        let rows = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
            .all(conn)
            .await?;
        if rows.is_empty() {
            return Ok(TraktWatchlistSyncBatchResult::default());
        }

        let user_ids: Vec<String> = rows.iter().map(|r| r.user_id.clone()).collect();
        let active_user_ids = IamService::filter_active_user_ids_conn(conn, &user_ids).await?;

        let mut batch = TraktWatchlistSyncBatchResult::default();
        for row in rows {
            if cancel.is_cancelled() {
                break;
            }
            if !active_user_ids.contains(&row.user_id) {
                continue;
            }
            let Ok(uid) = UserId::from_str(&row.user_id) else {
                continue;
            };
            batch.users_processed += 1;
            match self
                .sync_trakt_watchlist_for_user(uid, false, cancel.clone())
                .await
            {
                Ok(res) => {
                    batch.total_upserted += res.upserted;
                    batch.total_requests_created += res.requests_created;
                    batch.results.push(res);
                }
                Err(err) => {
                    tracing::warn!(
                        user_id = %uid,
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Trakt watchlist sync failed for user"
                    );
                    batch.users_failed += 1;
                }
            }
        }
        Ok(batch)
    }

    /// Syncs a user's linked Trakt watchlist into `user_watchlist_items` and optionally
    /// creates auto-requests via the unified auto-request engine.
    pub async fn sync_trakt_watchlist_for_user(
        &self,
        user_id: UserId,
        force: bool,
        cancel: CancellationToken,
    ) -> Result<TraktWatchlistSyncUserResult, CoreError> {
        let conn = self.db.read().conn();
        if IamService::load_active_principal_conn(conn, user_id)
            .await?
            .is_none()
        {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                ..Default::default()
            });
        }

        let link = user_watchlist_links::Entity::find()
            .filter(user_watchlist_links::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_links::Column::Provider.eq(PROVIDER_TRAKT))
            .one(conn)
            .await?
            .ok_or_else(|| {
                CoreError::NotFound(format!("Trakt account link not found for user {user_id}"))
            })?;

        let enc = link.api_key_enc.trim();
        if enc.is_empty() {
            return Err(CoreError::validation(
                "Trakt account is not linked for this user",
                None::<&str>,
            ));
        }

        let client = self.settings.trakt_client().await?;
        let stored_token = self.decrypt_trakt_token(user_id, enc)?;
        let Some(mut active_token) = self
            .resolve_or_refresh_trakt_token(&client, link.id, user_id, stored_token, false)
            .await?
        else {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                token_stale: true,
                ..Default::default()
            });
        };

        let saved_meta: TraktLinkMetadata = link
            .metadata_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        // Check /sync/last_activities to skip redundant full fetches on scheduled runs.
        let mut latest_watermark: Option<String> = None;
        match client.get_last_activities(&active_token.access_token).await {
            Ok(act) => {
                let wm = act.watchlist_watermark();
                if !force
                    && link.last_synced_at.is_some()
                    && saved_meta.watchlist_watermark.as_deref() == Some(wm.as_str())
                {
                    self.mark_trakt_synced(link.id, Some(wm)).await;
                    return Ok(TraktWatchlistSyncUserResult {
                        user_id: user_id.to_string(),
                        skipped_unchanged: true,
                        ..Default::default()
                    });
                }
                latest_watermark = Some(wm);
            }
            Err(err)
                if err
                    .downcast_ref::<TraktApiError>()
                    .is_some_and(TraktApiError::is_unauthorized) =>
            {
                let Some(refreshed) = self
                    .resolve_or_refresh_trakt_token(
                        &client,
                        link.id,
                        user_id,
                        active_token,
                        true,
                    )
                    .await?
                else {
                    return Ok(TraktWatchlistSyncUserResult {
                        user_id: user_id.to_string(),
                        token_stale: true,
                        ..Default::default()
                    });
                };
                active_token = refreshed;
                if let Ok(act) = client.get_last_activities(&active_token.access_token).await {
                    latest_watermark = Some(act.watchlist_watermark());
                }
            }
            Err(err) => {
                tracing::debug!(
                    user_id = %user_id,
                    error = %redact_secrets_in_text(&err.to_string()),
                    "Trakt last_activities check failed; proceeding with full watchlist fetch"
                );
            }
        }

        let mut all_items: Vec<TraktItem> = Vec::new();
        let mut page = 1u32;
        let mut exhausted = false;
        let mut retried_after_refresh = false;

        while page <= TRAKT_WATCHLIST_MAX_PAGES {
            if cancel.is_cancelled() {
                break;
            }
            match client
                .fetch_sync_watchlist(&active_token.access_token, None, page, TRAKT_WATCHLIST_PAGE_SIZE)
                .await
            {
                Ok(resp) => {
                    if resp.raw_count == 0 {
                        exhausted = true;
                        break;
                    }
                    all_items.extend(resp.items);
                    if resp.page_count.is_some_and(|pc| page >= pc)
                        || (resp.raw_count as u32) < TRAKT_WATCHLIST_PAGE_SIZE
                    {
                        exhausted = true;
                        break;
                    }
                    if all_items.len() >= TRAKT_WATCHLIST_MAX_ITEMS {
                        break;
                    }
                    page += 1;
                }
                Err(err)
                    if !retried_after_refresh
                        && err
                            .downcast_ref::<TraktApiError>()
                            .is_some_and(TraktApiError::is_unauthorized) =>
                {
                    retried_after_refresh = true;
                    let Some(refreshed) = self
                        .resolve_or_refresh_trakt_token(
                            &client,
                            link.id,
                            user_id,
                            active_token,
                            true,
                        )
                        .await?
                    else {
                        return Ok(TraktWatchlistSyncUserResult {
                            user_id: user_id.to_string(),
                            token_stale: true,
                            ..Default::default()
                        });
                    };
                    active_token = refreshed;
                }
                Err(err) => {
                    if err
                        .downcast_ref::<TraktApiError>()
                        .is_some_and(TraktApiError::is_unauthorized)
                    {
                        self.mark_trakt_token_stale_if_unchanged(
                            link.id,
                            user_id,
                            &active_token.refresh_token,
                        )
                        .await;
                        return Ok(TraktWatchlistSyncUserResult {
                            user_id: user_id.to_string(),
                            token_stale: true,
                            ..Default::default()
                        });
                    }
                    return Err(CoreError::External(redact_secrets_in_text(
                        &err.to_string(),
                    )));
                }
            }
        }

        if cancel.is_cancelled() {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                fetched: all_items.len(),
                truncated: true,
                ..Default::default()
            });
        }

        let truncated = !exhausted;
        if truncated {
            tracing::warn!(
                user_id = %user_id,
                fetched = all_items.len(),
                "Skipping Trakt watchlist pruning and watermark advancement because sync was truncated"
            );
        }

        // Pre-load known local posters (catalog + existing watchlist rows) only for fetched TMDB IDs.
        let fetched_tmdb_ids: Vec<i32> = all_items
            .iter()
            .filter_map(|i| i.tmdb_id.filter(|&id| id > 0))
            .collect();
        let known_posters = self
            .load_known_posters_for_user(user_id, &fetched_tmdb_ids)
            .await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let mut imdb_lookups = 0usize;
        let mut poster_lookups = 0usize;

        let now = Utc::now().fixed_offset();
        let mut resolved = Vec::new();
        let mut current_keys: HashSet<(String, i32)> = HashSet::new();
        for item in &all_items {
            if cancel.is_cancelled() {
                return Ok(TraktWatchlistSyncUserResult {
                    user_id: user_id.to_string(),
                    fetched: all_items.len(),
                    truncated: true,
                    ..Default::default()
                });
            }
            let mut tmdb_id = item.tmdb_id.filter(|&id| id > 0);
            let mut poster_url: Option<String> = None;
            if tmdb_id.is_none()
                && let Some(ref imdb) = item.imdb_id
                && imdb_lookups < MAX_IMDB_LOOKUPS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                imdb_lookups += 1;
                let found = match item.media_type {
                    MediaType::Movie => tmdb.find_movie_by_imdb_id(imdb).await.ok().flatten(),
                    MediaType::Series | MediaType::Anime => {
                        tmdb.find_tv_by_imdb_id(imdb).await.ok().flatten()
                    }
                };
                if let Some(first) = found {
                    tmdb_id = Some(first.tmdb_id);
                    poster_url = crate::sanitize_poster_url(first.poster_url.as_deref());
                }
            }
            let Some(tmdb_id) = tmdb_id else {
                continue;
            };
            let mt_str = item.media_type.as_str().to_string();
            if !current_keys.insert((mt_str.clone(), tmdb_id)) {
                continue;
            }
            if poster_url.is_none() {
                poster_url = known_posters.get(&(item.media_type, tmdb_id)).cloned();
            }
            if poster_url.is_none()
                && poster_lookups < MAX_POSTER_LOOKUPS_PER_SYNC
                && let Some(ref tmdb) = tmdb_client
            {
                poster_lookups += 1;
                let fetched_poster = match item.media_type {
                    MediaType::Movie => tmdb
                        .movie_details(tmdb_id)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                    MediaType::Series | MediaType::Anime => tmdb
                        .tv_details(tmdb_id)
                        .await
                        .ok()
                        .and_then(|d| d.poster_url),
                };
                poster_url = crate::sanitize_poster_url(fetched_poster.as_deref());
            }
            resolved.push((mt_str, item.media_type, tmdb_id, item, poster_url));
        }

        let upserted = resolved.len();
        let current_keys_clone = current_keys.clone();
        let models: Vec<user_watchlist_items::ActiveModel> = resolved
            .iter()
            .map(|(mt_str, _, tmdb_id, item, poster_url)| user_watchlist_items::ActiveModel {
                user_id: Set(user_id.to_string()),
                media_type: Set(mt_str.clone()),
                tmdb_id: Set(*tmdb_id),
                tvdb_id: Set(item.tvdb_id),
                imdb_id: Set(item.imdb_id.clone()),
                title: Set(item.title.chars().take(500).collect()),
                year: Set(item.year),
                poster_url: Set(poster_url.clone()),
                source: Set(WatchlistSource::Trakt.as_str().to_string()),
                external_rating_key: Set(item.trakt_id.map(|id| id.to_string())),
                added_at: Set(now),
                synced_at: Set(Some(now)),
                ..Default::default()
            })
            .collect();

        let link_id = link.id;
        let watermark_to_save = (!truncated).then_some(latest_watermark).flatten();
        let watermark_meta_json = watermark_to_save.and_then(|wm| {
            serde_json::to_string(&TraktLinkMetadata {
                watchlist_watermark: Some(wm),
            })
            .ok()
        });
        let commit_res = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let lock_key = format!("marquee:watchlist:sync:{user_id}:trakt");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    if IamService::load_active_principal_conn(tx, user_id)
                        .await?
                        .is_none()
                    {
                        return Ok::<Option<usize>, CoreError>(None);
                    }
                    // Re-verify link still exists so an unlink racing with HTTP sync cannot leave
                    // ghost Trakt watchlist rows behind.
                    let Some(link_row) = user_watchlist_links::Entity::find_by_id(link_id)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<Option<usize>, CoreError>(None);
                    };
                    let mut rm_count = 0usize;
                    if !truncated {
                        let existing = user_watchlist_items::Entity::find()
                            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
                            .filter(
                                user_watchlist_items::Column::Source
                                    .eq(WatchlistSource::Trakt.as_str()),
                            )
                            .all(tx)
                            .await?;
                        let stale_ids: Vec<i64> = existing
                            .into_iter()
                            .filter(|row| {
                                !current_keys_clone.contains(&(row.media_type.clone(), row.tmdb_id))
                            })
                            .map(|row| row.id)
                            .collect();
                        for chunk in stale_ids.chunks(500) {
                            rm_count = rm_count.saturating_add(
                                user_watchlist_items::Entity::delete_many()
                                    .filter(user_watchlist_items::Column::Id.is_in(chunk.to_vec()))
                                    .exec(tx)
                                    .await?
                                    .rows_affected as usize,
                            );
                        }
                    }
                    for am in models {
                        user_watchlist_items::Entity::insert(am)
                            .on_conflict(
                                OnConflict::columns([
                                    user_watchlist_items::Column::UserId,
                                    user_watchlist_items::Column::MediaType,
                                    user_watchlist_items::Column::TmdbId,
                                    user_watchlist_items::Column::Source,
                                ])
                                .update_columns([
                                    user_watchlist_items::Column::Title,
                                    user_watchlist_items::Column::Year,
                                    user_watchlist_items::Column::PosterUrl,
                                    user_watchlist_items::Column::TvdbId,
                                    user_watchlist_items::Column::ImdbId,
                                    user_watchlist_items::Column::ExternalRatingKey,
                                    user_watchlist_items::Column::SyncedAt,
                                ])
                                .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }
                    let mut link_am: user_watchlist_links::ActiveModel = link_row.into();
                    link_am.token_stale = Set(false);
                    link_am.last_synced_at = Set(Some(now));
                    if let Some(mj) = watermark_meta_json {
                        link_am.metadata_json = Set(Some(mj));
                    }
                    link_am.updated_at = Set(now);
                    link_am.update(tx).await?;
                    Ok::<Option<usize>, CoreError>(Some(rm_count))
                })
            })
            .await?;

        let Some(removed) = commit_res else {
            return Ok(TraktWatchlistSyncUserResult {
                user_id: user_id.to_string(),
                fetched: all_items.len(),
                ..Default::default()
            });
        };

        let auto_request_enabled = link.auto_request_enabled;
        let candidates: Vec<AutoRequestCandidate> = resolved
            .into_iter()
            .map(|(_, mt, tmdb_id, item, poster_url)| AutoRequestCandidate {
                media_type: mt,
                tmdb_id,
                tvdb_id: item.tvdb_id,
                imdb_id: item.imdb_id.clone(),
                title: item.title.clone(),
                year: item.year,
                poster_url,
            })
            .collect();
        let requests_created = self
            .process_auto_requests(
                user_id,
                &candidates,
                auto_request_enabled,
                auto_request_enabled,
                RequestSource::TraktWatchlist,
                Some("Auto-requested from Trakt Watchlist"),
                &cancel,
            )
            .await;

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        Ok(TraktWatchlistSyncUserResult {
            user_id: user_id.to_string(),
            fetched: all_items.len(),
            upserted,
            removed,
            requests_created,
            token_stale: false,
            skipped_unchanged: false,
            truncated,
        })
    }

    async fn load_known_posters_for_user(
        &self,
        user_id: UserId,
        tmdb_ids: &[i32],
    ) -> Result<HashMap<(MediaType, i32), String>, CoreError> {
        let conn = self.db.read().conn();
        let mut map = HashMap::new();

        // 1. Existing watchlist posters for this user.
        let wl_rows = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_items::Column::PosterUrl.is_not_null())
            .all(conn)
            .await?;
        for row in wl_rows {
            if let (Ok(mt), Some(url)) = (MediaType::from_str(&row.media_type), row.poster_url)
                && let Some(clean) = crate::sanitize_poster_url(Some(&url))
            {
                map.insert((mt, row.tmdb_id), clean);
            }
        }

        // 2. Local catalog posters keyed strictly by the fetched TMDB IDs (chunked IN queries).
        crate::catalog::load_known_catalog_posters(conn, tmdb_ids, &mut map).await?;
        Ok(map)
    }

}

pub struct TraktWatchlistSyncJobHandler;

#[async_trait]
impl JobHandler for TraktWatchlistSyncJobHandler {
    async fn handle(&self, ctx: JobContext) -> Result<Option<Value>, anyhow::Error> {
        if let Some(uid_str) = ctx.payload.get("user_id").and_then(Value::as_str) {
            let uid = UserId::from_str(uid_str).map_err(|e| {
                anyhow::anyhow!("Invalid user_id in trakt_watchlist_sync payload: {e}")
            })?;
            let force = ctx
                .payload
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let res = ctx
                .runtime
                .watchlist
                .sync_trakt_watchlist_for_user(uid, force, ctx.cancel.clone())
                .await?;
            return Ok(Some(serde_json::to_value(res)?));
        }

        let batch = ctx
            .runtime
            .watchlist
            .sync_all_trakt_watchlists(ctx.cancel.clone())
            .await?;
        Ok(Some(json!({
            "users_processed": batch.users_processed,
            "users_failed": batch.users_failed,
            "total_upserted": batch.total_upserted,
            "total_requests_created": batch.total_requests_created,
        })))
    }
}
