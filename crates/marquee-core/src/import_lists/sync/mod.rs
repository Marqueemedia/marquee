//! Import list sync engine: fetches remote provider lists, caches Discover snapshots,
//! and delegates `AddToLibrary` (`sync::library_add`) and `CreateRequest` (`sync::request_dispatch`).
//!
//! Owns `sync_due_lists`, `sync_list`, per-list sync locking, chunked dedup loading, and
//! `record_sync_status`. Does *not* own CRUD (`service.rs`) or job registration (`jobs.rs`).
//! Invariants: external HTTP runs outside write TXs with `select!` cancel; skips reconciliation
//! on truncated/unresolved fetches; preserves `last_item_count` on errors; never stamps `"ok"` on cancel.

mod library_add;
mod request_dispatch;

use std::collections::HashSet;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{Duration, Utc};
use marquee_db::PgLockExt;
use marquee_db::entities::{import_exclusions, import_list_items, import_lists, media_external_ids};
use marquee_domain::{
    ImportListAction, ImportListId, ImportListMediaFilter, ImportListSyncLevel, MediaType,
};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::lists::{ImportListFetchResult, import_list_capabilities};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QuerySelect, Set,
};
use tokio_util::sync::CancellationToken;

use library_add::DestinationCache;
use request_dispatch::{RequestDispatchContext, RequestPrepOutcome};

use super::ImportListService;
use super::oauth::is_oauth_unauthorized_error;
use super::provider_factory::SecretSource;
use super::resolve::{load_local_resolution_cache, resolve_external_items};
use super::types::ImportListSyncOutcome;
use super::validation::scrub_secret_message;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::iam::IamService;

const DB_IN_CHUNK_SIZE: usize = 500;

fn matches_media_filter(filter: ImportListMediaFilter, mt: MediaType) -> bool {
    match filter {
        ImportListMediaFilter::All => true,
        ImportListMediaFilter::Movie => mt == MediaType::Movie,
        ImportListMediaFilter::Series => mt == MediaType::Series,
        ImportListMediaFilter::Anime => mt == MediaType::Anime,
    }
}

impl ImportListService {
    pub async fn sync_due_lists(
        &self,
        cancel: CancellationToken,
    ) -> Result<Vec<ImportListSyncOutcome>, CoreError> {
        let lists = self.list_all_enabled().await?;
        let now = Utc::now();
        let mut outcomes = Vec::new();
        for list in lists {
            if cancel.is_cancelled() {
                break;
            }
            if !list.enabled {
                continue;
            }
            let due = match list.last_synced_at {
                None => true,
                Some(last) => {
                    now - last >= Duration::minutes(i64::from(list.sync_interval_minutes.max(60)))
                }
            };
            if !due {
                continue;
            }
            // Skip personal lists (including BrowseOnly) whose owner is disabled or lost `lists.personal`.
            if let Some(owner_uid) = list.owner_user_id {
                let conn = self.db.read().conn();
                let active_owner = IamService::load_active_principal_conn(conn, owner_uid)
                    .await?
                    .filter(|p| p.has_permission("lists.personal"));
                if active_owner.is_none() {
                    tracing::debug!(
                        import_list_id = list.id.as_i64(),
                        user_id = %owner_uid,
                        "Skipping scheduled sync for personal list with disabled or unpermitted owner"
                    );
                    continue;
                }
            }
            match self.sync_list(list.id, cancel.clone()).await {
                Ok(out) => outcomes.push(out),
                Err(err) => {
                    tracing::warn!(
                        import_list_id = list.id.as_i64(),
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Scheduled import list sync failed"
                    );
                }
            }
        }
        Ok(outcomes)
    }

    pub async fn sync_list(
        &self,
        id: ImportListId,
        cancel: CancellationToken,
    ) -> Result<ImportListSyncOutcome, CoreError> {
        let sync_lock = self
            .list_sync_locks
            .get_with(id.as_i64(), async { Arc::new(tokio::sync::Mutex::new(())) })
            .await;
        let _sync_guard = sync_lock.lock().await;

        let list = self.get_any(id).await?;
        let mut outcome = ImportListSyncOutcome {
            import_list_id: id.as_i64(),
            ..Default::default()
        };
        if cancel.is_cancelled() || !list.enabled {
            return Ok(outcome);
        }

        let secret = self
            .resolve_list_secret(None, Some(id), Some(list.provider))
            .await?;
        let secret_source = if secret.is_some() {
            SecretSource::SavedOrGrant
        } else {
            SecretSource::None
        };
        let is_personal = list.owner_user_id.is_some();
        let owner_user_id = list.owner_user_id;
        let provider = match self
            .build_provider(
                list.provider,
                &list.config,
                secret.as_deref().map(String::as_str),
                secret_source,
                Some(id),
                None,
                false,
                !is_personal,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => {
                let redacted =
                    scrub_secret_message(&e.to_string(), secret.as_deref().map(String::as_str));
                self.record_sync_status(id, "error", Some(redacted.clone()), None)
                    .await;
                return Err(CoreError::External(redacted));
            }
        };

        // 1. Fetch remote items outside any DB write transaction (with cancel select and 1x OAuth refresh retry).
        let fetch_cap = import_list_capabilities(list.provider).max_items_per_sync as usize;
        let first_fetch = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(outcome),
            res = provider.fetch_items(fetch_cap) => res,
        };
        let fetch_result: ImportListFetchResult = match first_fetch {
            Ok(res) => res,
            Err(e) if secret.is_some() && is_oauth_unauthorized_error(list.provider, &e) => {
                let latest_secret = self
                    .resolve_list_secret(None, Some(id), Some(list.provider))
                    .await?;
                let refreshed_provider = match self
                    .build_provider(
                        list.provider,
                        &list.config,
                        latest_secret.as_deref().map(String::as_str),
                        if latest_secret.is_some() {
                            SecretSource::SavedOrGrant
                        } else {
                            SecretSource::None
                        },
                        Some(id),
                        None,
                        true,
                        !is_personal,
                    )
                    .await
                {
                    Ok(p) => p,
                    Err(refresh_err) => {
                        let msg = scrub_secret_message(
                            &refresh_err.to_string(),
                            latest_secret.as_deref().map(String::as_str),
                        );
                        self.record_sync_status(id, "error", Some(msg.clone()), None)
                            .await;
                        return Err(CoreError::External(msg));
                    }
                };
                let retry_fetch = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(outcome),
                    res = refreshed_provider.fetch_items(fetch_cap) => res,
                };
                match retry_fetch {
                    Ok(res) => res,
                    Err(retry_err) => {
                        let msg = scrub_secret_message(
                            &retry_err.to_string(),
                            latest_secret.as_deref().map(String::as_str),
                        );
                        self.record_sync_status(id, "error", Some(msg.clone()), None)
                            .await;
                        return Err(CoreError::External(msg));
                    }
                }
            }
            Err(e) => {
                let msg =
                    scrub_secret_message(&e.to_string(), secret.as_deref().map(String::as_str));
                self.record_sync_status(id, "error", Some(msg.clone()), None)
                    .await;
                return Err(CoreError::External(msg));
            }
        };
        outcome.fetched = fetch_result.items.len();

        // 2. Resolve TMDB IDs & missing poster URLs (local DB cache first, bounded TMDB fallback).
        let local_cache =
            load_local_resolution_cache(self.db.read().conn(), id, &fetch_result.items).await?;
        let tmdb_client = self.settings.tmdb_client().await.ok();
        let Some(resolve_outcome) =
            resolve_external_items(fetch_result.items, &local_cache, tmdb_client.as_ref(), &cancel)
                .await
        else {
            return Ok(outcome);
        };
        let resolved = resolve_outcome.items;
        let unresolved_count = resolve_outcome.unresolved_count;

        // 3. Replace cached snapshot while locking parent row to guard against concurrent deletion/disable.
        let now = Utc::now().fixed_offset();
        let cached_count = resolved.len();
        let snapshot_rows: Vec<import_list_items::ActiveModel> = resolved
            .iter()
            .map(|item| import_list_items::ActiveModel {
                import_list_id: Set(id.as_i64()),
                rank: Set(item.rank),
                media_type: Set(item.media_type.as_str().to_string()),
                tmdb_id: Set(item.tmdb_id),
                imdb_id: Set(item.imdb_id.clone()),
                tvdb_id: Set(item.tvdb_id),
                title: Set(item.title.chars().take(500).collect()),
                year: Set(item.year),
                poster_url: Set(item.poster_url.clone()),
                overview: Set(item.overview.clone()),
                vote_average: Set(item.vote_average),
                synced_at: Set(now),
                ..Default::default()
            })
            .collect();

        let still_active = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    let Some(parent) = import_lists::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    else {
                        return Ok::<bool, CoreError>(false);
                    };
                    if !parent.enabled {
                        return Ok(false);
                    }
                    import_list_items::Entity::delete_many()
                        .filter(import_list_items::Column::ImportListId.eq(id.as_i64()))
                        .exec(tx)
                        .await?;
                    if !snapshot_rows.is_empty() {
                        for chunk in snapshot_rows.chunks(100) {
                            import_list_items::Entity::insert_many(chunk.to_vec())
                                .exec(tx)
                                .await?;
                        }
                    }
                    Ok(true)
                })
            })
            .await?;
        if !still_active {
            return Ok(outcome);
        }
        outcome.cached_items = cached_count;

        if list.action == ImportListAction::BrowseOnly {
            self.record_sync_status(id, "ok", None, Some(cached_count as i32))
                .await;
            self.events.publish(DomainEvent::ImportListSynced {
                import_list_id: id,
                owner_user_id,
                item_count: cached_count as i32,
            });
            return Ok(outcome);
        }

        // 5. Load exclusions and existing catalog external IDs via chunked IN queries (no full-table scan).
        let ((tmdb_exclusions, tvdb_exclusions), existing_tmdb_keys) =
            load_dedup_sets(self.db.read().conn(), &resolved).await?;

        // 6. Prepare action-specific caches once before the loop.
        let mut degraded_notice: Option<String> = None;
        let mut request_ctx: Option<RequestDispatchContext> = None;
        if list.action == ImportListAction::CreateRequest {
            match RequestDispatchContext::prepare(self, &list, is_personal).await? {
                RequestPrepOutcome::Ready(ctx) => request_ctx = Some(*ctx),
                RequestPrepOutcome::Degraded(msg) => degraded_notice = Some(msg),
                RequestPrepOutcome::Fatal(msg) => {
                    outcome.errors += 1;
                    self.record_sync_status(id, "error", Some(msg), Some(cached_count as i32))
                        .await;
                    self.events.publish(DomainEvent::ImportListSynced {
                        import_list_id: id,
                        owner_user_id,
                        item_count: cached_count as i32,
                    });
                    return Ok(outcome);
                }
            }
        }
        let dest_cache = if list.action == ImportListAction::AddToLibrary && !is_personal {
            Some(DestinationCache::load(self).await?)
        } else {
            None
        };

        // 7. Process candidates up to `max_items_per_sync`.
        let mut additions_this_run = 0usize;
        let max_add = list.max_items_per_sync.clamp(1, 500) as usize;
        for item in &resolved {
            if cancel.is_cancelled() || additions_this_run >= max_add {
                break;
            }
            if !matches_media_filter(list.media_filter, item.media_type) {
                outcome.skipped_filtered += 1;
                continue;
            }
            if let Some(min_yr) = list.min_year
                && item.year.is_some_and(|y| y < min_yr)
            {
                outcome.skipped_filtered += 1;
                continue;
            }
            if let Some(min_rt) = list.min_rating
                && item.score.is_some_and(|s| s < min_rt)
            {
                outcome.skipped_filtered += 1;
                continue;
            }
            if tmdb_exclusions.contains(&(item.media_type, item.tmdb_id))
                || item
                    .tvdb_id
                    .is_some_and(|tvdb| tvdb_exclusions.contains(&(item.media_type, tvdb)))
            {
                outcome.skipped_excluded += 1;
                continue;
            }
            if existing_tmdb_keys.contains(&(item.media_type, item.tmdb_id)) {
                outcome.skipped_existing += 1;
                continue;
            }

            match list.action {
                ImportListAction::BrowseOnly => {}
                ImportListAction::AddToLibrary => {
                    let Some(ref dc) = dest_cache else {
                        outcome.skipped_filtered += 1;
                        continue;
                    };
                    match self.add_item_to_library(&list, item, dc).await {
                        Ok(()) => {
                            additions_this_run += 1;
                            outcome.added_to_library += 1;
                        }
                        Err(err) => {
                            tracing::warn!(
                                import_list_id = id.as_i64(),
                                tmdb_id = item.tmdb_id,
                                error = %redact_secrets_in_text(&err.to_string()),
                                "Failed adding import list item to library"
                            );
                            outcome.errors += 1;
                        }
                    }
                }
                ImportListAction::CreateRequest => {
                    let Some(ref mut rctx) = request_ctx else {
                        if degraded_notice.is_none() {
                            outcome.errors += 1;
                        }
                        continue;
                    };
                    if rctx.dispatch(self, &list, item, &mut outcome).await {
                        additions_this_run += 1;
                    }
                }
            }
        }

        // Never stamp `"ok"` / `last_synced_at = now` if cancelled mid-run.
        if cancel.is_cancelled() {
            return Ok(outcome);
        }

        // 8. Reconcile dropped items only on complete, non-truncated, fully-resolved global AddToLibrary syncs.
        if list.action == ImportListAction::AddToLibrary
            && !is_personal
            && list.sync_level != ImportListSyncLevel::Disabled
        {
            if fetch_result.truncated || unresolved_count > 0 || resolved.is_empty() {
                tracing::warn!(
                    import_list_id = id.as_i64(),
                    truncated = fetch_result.truncated,
                    unresolved_count,
                    resolved_count = resolved.len(),
                    "Skipping import list sync_level reconciliation because upstream fetch was incomplete"
                );
            } else {
                let latest_row = import_lists::Entity::find_by_id(id.as_i64())
                    .one(self.db.read().conn())
                    .await?;
                let still_matches = latest_row.as_ref().is_some_and(|r| {
                    r.enabled
                        && r.owner_user_id.is_none()
                        && r.action == ImportListAction::AddToLibrary.as_str()
                        && r.sync_level == list.sync_level.as_str()
                });
                if still_matches
                    && let Err(err) = self
                        .reconcile_sync_level(&list, &resolved, &cancel, &mut outcome)
                        .await
                {
                    tracing::warn!(
                        import_list_id = id.as_i64(),
                        error = %redact_secrets_in_text(&err.to_string()),
                        "Import list sync_level reconciliation aborted due to DB error"
                    );
                    outcome.errors += 1;
                }
            }
        }

        if cancel.is_cancelled() {
            return Ok(outcome);
        }

        let status = if outcome.errors > 0 { "partial" } else { "ok" };
        let err_msg = if outcome.errors > 0 {
            Some(format!("{} item(s) failed during sync", outcome.errors))
        } else {
            degraded_notice
        };
        self.record_sync_status(id, status, err_msg, Some(cached_count as i32))
            .await;
        self.events.publish(DomainEvent::ImportListSynced {
            import_list_id: id,
            owner_user_id,
            item_count: cached_count as i32,
        });
        Ok(outcome)
    }

    async fn record_sync_status(
        &self,
        id: ImportListId,
        status: &str,
        error: Option<String>,
        item_count: Option<i32>,
    ) {
        let now = Utc::now().fixed_offset();
        let status_owned = status.to_string();
        let _ = self
            .db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(row) = import_lists::Entity::find_by_id(id.as_i64())
                        .lock_exclusive_pg(tx)
                        .one(tx)
                        .await?
                    {
                        let preserved_count = row.last_item_count;
                        let mut am: import_lists::ActiveModel = row.into();
                        am.last_synced_at = Set(Some(now));
                        am.last_sync_status = Set(Some(status_owned));
                        am.last_sync_error = Set(error);
                        am.last_item_count = Set(item_count.unwrap_or(preserved_count));
                        am.updated_at = Set(now);
                        am.update(tx).await?;
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await;
    }
}

type DedupSets = ((HashSet<(MediaType, i32)>, HashSet<(MediaType, i32)>), HashSet<(MediaType, i32)>);

async fn load_dedup_sets(
    conn: &sea_orm::DatabaseConnection,
    resolved: &[super::resolve::ResolvedListItem],
) -> Result<DedupSets, CoreError> {
    let mut tmdb_excl = HashSet::new();
    let mut tvdb_excl = HashSet::new();
    let mut existing = HashSet::new();
    if resolved.is_empty() {
        return Ok(((tmdb_excl, tvdb_excl), existing));
    }

    let tmdb_ids: Vec<i32> = resolved
        .iter()
        .map(|i| i.tmdb_id)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let tvdb_ids: Vec<i32> = resolved
        .iter()
        .filter_map(|i| i.tvdb_id.filter(|&v| v > 0))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    for chunk in tmdb_ids.chunks(DB_IN_CHUNK_SIZE) {
        let rows = import_exclusions::Entity::find()
            .filter(import_exclusions::Column::TmdbId.is_in(chunk.iter().copied()))
            .all(conn)
            .await?;
        for e in rows {
            if let Ok(mt) = MediaType::from_str(&e.media_type)
                && let Some(tid) = e.tmdb_id
            {
                tmdb_excl.insert((mt, tid));
            }
        }
    }
    for chunk in tvdb_ids.chunks(DB_IN_CHUNK_SIZE) {
        let rows = import_exclusions::Entity::find()
            .filter(import_exclusions::Column::TvdbId.is_in(chunk.iter().copied()))
            .all(conn)
            .await?;
        for e in rows {
            if let Ok(mt) = MediaType::from_str(&e.media_type)
                && let Some(tvdb) = e.tvdb_id
            {
                tvdb_excl.insert((mt, tvdb));
            }
        }
    }

    let tmdb_id_strs: Vec<String> = tmdb_ids.into_iter().map(|v| v.to_string()).collect();
    for chunk in tmdb_id_strs.chunks(DB_IN_CHUNK_SIZE) {
        let rows: Vec<(String, String)> = media_external_ids::Entity::find()
            .select_only()
            .column(media_external_ids::Column::Provider)
            .column(media_external_ids::Column::ExternalId)
            .filter(media_external_ids::Column::Provider.is_in(["tmdb_movie", "tmdb_tv"]))
            .filter(media_external_ids::Column::ExternalId.is_in(chunk.iter().cloned()))
            .into_tuple()
            .all(conn)
            .await?;
        for (provider, ext_id) in rows {
            if let Ok(tid) = ext_id.trim().parse::<i32>() {
                if provider == "tmdb_movie" {
                    existing.insert((MediaType::Movie, tid));
                } else {
                    existing.insert((MediaType::Series, tid));
                    existing.insert((MediaType::Anime, tid));
                }
            }
        }
    }

    Ok(((tmdb_excl, tvdb_excl), existing))
}
