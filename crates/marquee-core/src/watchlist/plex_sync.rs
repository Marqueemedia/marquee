//! Plex Discover Watchlist synchronization (`source = 'plex'`).
//!
//! Owns fetching paginated Plex Discover watchlists, caching ratingKey-to-TMDB resolutions,
//! upserting/pruning `user_watchlist_items`, and delegating auto-request creation to
//! `watchlist::auto_request`.
//! Does *not* query Core `users`, `user_identities`, or `settings` directly — obtains decrypted
//! Plex tokens, active-user rosters, and token-stale updates exclusively through Core
//! `ExternalAuthService`, and reads per-user preferences from `user_watchlist_preferences`.
//! Invariants: skips pruning whenever upstream Plex pagination is truncated (or uncached GUID
//! lookup budget is exhausted) so large watchlists (>2,000 items) never suffer accidental deletion.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use marquee_db::{acquire_tx_advisory_locks, entities::user_watchlist_items};
use marquee_domain::{MediaType, QualityProfileId, RequestSource, UserId, WatchlistSource};
use marquee_integrations::http::redact_secrets_in_text;
use marquee_integrations::{PlexWatchlistClient, PlexWatchlistError, PlexWatchlistFetchResult};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Set};
use tokio_util::sync::CancellationToken;

use super::WatchlistService;
use super::auto_request::AutoRequestCandidate;
use super::types::{PlexWatchlistSyncBatchResult, PlexWatchlistSyncUserResult};
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::external_auth::ExternalAuthService;

const MAX_UNCACHED_METADATA_LOOKUPS: usize = 100;
const MAX_TITLE_CHARS: usize = 512;
const MAX_IMDB_CHARS: usize = 32;

struct ResolvedPlexWatchlistRow {
    media_type: MediaType,
    tmdb_id: i32,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    title: String,
    year: Option<i32>,
    poster_url: Option<String>,
    rating_key: String,
    added_at: DateTime<Utc>,
}

impl WatchlistService {
    fn plex_watchlist_client(&self) -> PlexWatchlistClient {
        let mut client = PlexWatchlistClient::new(self.http.clone(), self.http_resilience.clone());
        if let Some(ref base) = self.plex_discover_base_url {
            client = client.with_base_url(base);
        }
        if let Some(max_pages) = self.plex_max_pages {
            client = client.with_max_pages(max_pages);
        }
        client
    }

    /// Syncs a single user's Plex Discover Watchlist (`source = 'plex'`) without touching any
    /// `source = 'local'` bookmarks, and optionally triggers auto-requests for unowned items when
    /// the user has enabled `plex_auto_request_movies` / `plex_auto_request_tv`.
    pub async fn sync_plex_watchlist_for_user(
        &self,
        user_id: UserId,
    ) -> Result<PlexWatchlistSyncUserResult, CoreError> {
        self.sync_plex_watchlist_for_user_with_cancel(user_id, &CancellationToken::new())
            .await
    }

    pub(super) async fn sync_plex_watchlist_for_user_with_cancel(
        &self,
        user_id: UserId,
        cancel: &CancellationToken,
    ) -> Result<PlexWatchlistSyncUserResult, CoreError> {
        let uid_str = user_id.to_string();
        let ext_auth = self.external_auth_service();

        let token_handle = match ext_auth.get_provider_token(user_id, "plex", true).await {
            Ok(Some(handle)) => handle,
            Ok(None) => {
                return Ok(PlexWatchlistSyncUserResult {
                    user_id,
                    synced_items: 0,
                    pruned_items: 0,
                    skipped_unmatched: 0,
                    auto_requested: 0,
                    token_stale: false,
                    truncated: false,
                    skipped_reason: Some("no_plex_token".to_string()),
                });
            }
            Err(err) => {
                tracing::warn!(
                    user_id = %uid_str,
                    error = %err,
                    "Failed loading/decrypting stored Plex token during watchlist sync"
                );
                return Ok(PlexWatchlistSyncUserResult {
                    user_id,
                    synced_items: 0,
                    pruned_items: 0,
                    skipped_unmatched: 0,
                    auto_requested: 0,
                    token_stale: true,
                    truncated: false,
                    skipped_reason: Some("token_decrypt_failed".to_string()),
                });
            }
        };

        let conn = self.db.read().conn();
        // Cache existing `external_rating_key -> (tmdb_id, tvdb_id, imdb_id)` from ReadDb so
        // previously resolved Plex items don't require extra `/library/metadata/{ratingKey}` calls.
        let existing_plex_rows = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
            .filter(user_watchlist_items::Column::Source.eq(WatchlistSource::Plex.as_str()))
            .all(conn)
            .await?;

        let mut cached_by_rating_key: HashMap<String, (i32, Option<i32>, Option<String>)> =
            HashMap::new();
        for row in &existing_plex_rows {
            if let Some(ref rk) = row.external_rating_key {
                cached_by_rating_key.insert(
                    rk.clone(),
                    (row.tmdb_id, row.tvdb_id, row.imdb_id.clone()),
                );
            }
        }

        let plex_client = self.plex_watchlist_client();

        // External HTTP calls run strictly outside any DB write transaction.
        let PlexWatchlistFetchResult {
            entries: raw_entries,
            truncated,
        } = match plex_client
            .fetch_watchlist(&token_handle.access_token, &token_handle.instance_client_id)
            .await
        {
            Ok(fetched) => fetched,
            Err(PlexWatchlistError::Unauthorized(_)) => {
                tracing::info!(
                    user_id = %uid_str,
                    "Plex Discover returned 401/403 during watchlist sync; marking token stale"
                );
                let _ = ext_auth
                    .mark_token_stale_if_unchanged(
                        token_handle.identity_id,
                        &token_handle.raw_token_enc,
                        true,
                    )
                    .await;
                return Ok(PlexWatchlistSyncUserResult {
                    user_id,
                    synced_items: 0,
                    pruned_items: 0,
                    skipped_unmatched: 0,
                    auto_requested: 0,
                    token_stale: true,
                    truncated: false,
                    skipped_reason: Some("token_unauthorized".to_string()),
                });
            }
            Err(err) => {
                return Err(CoreError::External(redact_secrets_in_text(
                    &err.to_string(),
                )));
            }
        };

        let now = Utc::now();
        let mut metadata_lookups = 0usize;
        let mut skipped_unmatched = 0usize;
        let mut hit_lookup_budget = false;
        let mut deduped: BTreeMap<(MediaType, i32), ResolvedPlexWatchlistRow> = BTreeMap::new();

        for entry in raw_entries {
            if cancel.is_cancelled() {
                break;
            }
            let mut tmdb_id = entry.guids.tmdb_id;
            let mut tvdb_id = entry.guids.tvdb_id;
            let mut imdb_id = entry.guids.imdb_id;

            if tmdb_id.is_none()
                && let Some((cached_tmdb, cached_tvdb, cached_imdb)) =
                    cached_by_rating_key.get(&entry.rating_key)
            {
                tmdb_id = Some(*cached_tmdb);
                if tvdb_id.is_none() {
                    tvdb_id = *cached_tvdb;
                }
                if imdb_id.is_none() {
                    imdb_id = cached_imdb.clone();
                }
            }

            if tmdb_id.is_none() {
                if metadata_lookups < MAX_UNCACHED_METADATA_LOOKUPS {
                    metadata_lookups += 1;
                    match plex_client
                        .fetch_metadata_guids(
                            &token_handle.access_token,
                            &token_handle.instance_client_id,
                            &entry.rating_key,
                        )
                        .await
                    {
                        Ok(guids) => {
                            tmdb_id = guids.tmdb_id;
                            if tvdb_id.is_none() {
                                tvdb_id = guids.tvdb_id;
                            }
                            if imdb_id.is_none() {
                                imdb_id = guids.imdb_id;
                            }
                        }
                        Err(PlexWatchlistError::Unauthorized(_)) => {
                            let _ = ext_auth
                                .mark_token_stale_if_unchanged(
                                    token_handle.identity_id,
                                    &token_handle.raw_token_enc,
                                    true,
                                )
                                .await;
                            return Ok(PlexWatchlistSyncUserResult {
                                user_id,
                                synced_items: 0,
                                pruned_items: 0,
                                skipped_unmatched,
                                auto_requested: 0,
                                token_stale: true,
                                truncated,
                                skipped_reason: Some("token_unauthorized".to_string()),
                            });
                        }
                        Err(err) => {
                            tracing::debug!(
                                user_id = %uid_str,
                                rating_key = %entry.rating_key,
                                error = %err,
                                "Plex Discover metadata GUID lookup failed; skipping item"
                            );
                        }
                    }
                } else {
                    hit_lookup_budget = true;
                }
            }

            let Some(resolved_tmdb_id) = tmdb_id.filter(|&id| id > 0) else {
                skipped_unmatched += 1;
                continue;
            };

            let title: String = entry.title.trim().chars().take(MAX_TITLE_CHARS).collect();
            if title.is_empty() {
                skipped_unmatched += 1;
                continue;
            }
            let clean_imdb = imdb_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(MAX_IMDB_CHARS).collect::<String>());
            let added_at = entry.watchlisted_at.unwrap_or(now);

            let key = (entry.media_type, resolved_tmdb_id);
            let replace = deduped
                .get(&key)
                .is_none_or(|prev| added_at >= prev.added_at);
            if replace {
                deduped.insert(
                    key,
                    ResolvedPlexWatchlistRow {
                        media_type: entry.media_type,
                        tmdb_id: resolved_tmdb_id,
                        tvdb_id,
                        imdb_id: clean_imdb,
                        title,
                        year: entry.year,
                        poster_url: crate::sanitize_poster_url(entry.poster_url.as_deref()),
                        rating_key: entry.rating_key,
                        added_at,
                    },
                );
            }
        }

        let resolved_items: Vec<ResolvedPlexWatchlistRow> = deduped.into_values().collect();
        let active_keys: HashSet<(MediaType, i32)> = resolved_items
            .iter()
            .map(|r| (r.media_type, r.tmdb_id))
            .collect();
        let synced_items = resolved_items.len();

        let skip_pruning = truncated || hit_lookup_budget || cancel.is_cancelled();
        if skip_pruning {
            tracing::warn!(
                user_id = %uid_str,
                truncated,
                hit_lookup_budget,
                cancelled = cancel.is_cancelled(),
                "Skipping Plex watchlist pruning because upstream fetch or GUID resolution was incomplete"
            );
        }

        let was_stale = token_handle.token_stale;
        let ident_id = token_handle.identity_id;
        let now_fixed = now.fixed_offset();

        // Single atomic write_tx: serialize per-(user, plex), verify identity is still active
        // and user not disabled, clear stale flag if needed, upsert rows, and prune in 500-item chunks.
        let commit_res = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let resolved_items = resolved_items
                    .iter()
                    .map(|r| {
                        (
                            r.media_type,
                            r.tmdb_id,
                            r.tvdb_id,
                            r.imdb_id.clone(),
                            r.title.clone(),
                            r.year,
                            r.poster_url.clone(),
                            r.rating_key.clone(),
                            r.added_at.fixed_offset(),
                        )
                    })
                    .collect::<Vec<_>>();
                let active_keys = active_keys.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:watchlist:sync:{user_id}:plex");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    if !ExternalAuthService::has_active_provider_token_tx(tx, ident_id, user_id)
                        .await?
                    {
                        return Ok::<Option<u64>, CoreError>(None);
                    }

                    if was_stale {
                        ExternalAuthService::mark_token_stale_tx(tx, ident_id, false).await?;
                    }

                    for (
                        media_type,
                        tmdb_id,
                        tvdb_id,
                        imdb_id,
                        title,
                        year,
                        poster_url,
                        rating_key,
                        added_at,
                    ) in resolved_items
                    {
                        let model = user_watchlist_items::ActiveModel {
                            user_id: Set(uid_str.clone()),
                            media_type: Set(media_type.as_str().to_string()),
                            tmdb_id: Set(tmdb_id),
                            tvdb_id: Set(tvdb_id),
                            imdb_id: Set(imdb_id),
                            title: Set(title),
                            year: Set(year),
                            poster_url: Set(poster_url),
                            source: Set(WatchlistSource::Plex.as_str().to_string()),
                            external_rating_key: Set(Some(rating_key)),
                            added_at: Set(added_at),
                            synced_at: Set(Some(now_fixed)),
                            ..Default::default()
                        };
                        user_watchlist_items::Entity::insert(model)
                            .on_conflict(
                                OnConflict::columns([
                                    user_watchlist_items::Column::UserId,
                                    user_watchlist_items::Column::MediaType,
                                    user_watchlist_items::Column::TmdbId,
                                    user_watchlist_items::Column::Source,
                                ])
                                .update_columns([
                                    user_watchlist_items::Column::TvdbId,
                                    user_watchlist_items::Column::ImdbId,
                                    user_watchlist_items::Column::Title,
                                    user_watchlist_items::Column::Year,
                                    user_watchlist_items::Column::PosterUrl,
                                    user_watchlist_items::Column::ExternalRatingKey,
                                    user_watchlist_items::Column::AddedAt,
                                    user_watchlist_items::Column::SyncedAt,
                                ])
                                .to_owned(),
                            )
                            .exec(tx)
                            .await?;
                    }

                    if skip_pruning {
                        return Ok::<Option<u64>, CoreError>(Some(0));
                    }

                    let current_plex = user_watchlist_items::Entity::find()
                        .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::Plex.as_str()),
                        )
                        .all(tx)
                        .await?;

                    let stale_ids: Vec<i64> = current_plex
                        .into_iter()
                        .filter(|row| {
                            MediaType::from_str(&row.media_type)
                                .map(|mt| !active_keys.contains(&(mt, row.tmdb_id)))
                                .unwrap_or(true)
                        })
                        .map(|row| row.id)
                        .collect();

                    let mut pruned = 0u64;
                    for chunk in stale_ids.chunks(500) {
                        pruned = pruned.saturating_add(
                            user_watchlist_items::Entity::delete_many()
                                .filter(user_watchlist_items::Column::Id.is_in(chunk.to_vec()))
                                .exec(tx)
                                .await?
                                .rows_affected,
                        );
                    }

                    Ok::<Option<u64>, CoreError>(Some(pruned))
                })
            })
            .await?;

        let Some(pruned_items) = commit_res else {
            return Ok(PlexWatchlistSyncUserResult {
                user_id,
                synced_items: 0,
                pruned_items: 0,
                skipped_unmatched,
                auto_requested: 0,
                token_stale: false,
                truncated,
                skipped_reason: Some("identity_removed_or_disabled".to_string()),
            });
        };

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });

        let prefs = self.get_user_preferences(user_id).await.unwrap_or(
            crate::requests::UserRequestPreferencesView {
                plex_auto_request_movies: false,
                plex_auto_request_tv: false,
            },
        );
        let candidates: Vec<AutoRequestCandidate> = resolved_items
            .into_iter()
            .map(|r| AutoRequestCandidate {
                media_type: r.media_type,
                tmdb_id: r.tmdb_id,
                tvdb_id: r.tvdb_id,
                imdb_id: r.imdb_id,
                title: r.title,
                year: r.year,
                poster_url: r.poster_url,
            })
            .collect();
        let auto_requested = self
            .process_auto_requests(
                user_id,
                &candidates,
                prefs.plex_auto_request_movies,
                prefs.plex_auto_request_tv,
                RequestSource::PlexWatchlist,
                None,
                cancel,
            )
            .await;

        Ok(PlexWatchlistSyncUserResult {
            user_id,
            synced_items,
            pruned_items,
            skipped_unmatched,
            auto_requested,
            token_stale: false,
            truncated,
            skipped_reason: None,
        })
    }

    pub(super) async fn default_granted_profile_id(
        &self,
        principal: &crate::auth::AuthPrincipal,
        media_type: MediaType,
    ) -> Option<QualityProfileId> {
        let conn = self.db.read().conn();
        let (grants, _) = crate::requests::resolve_principal_profile_grants_conn(
            conn,
            principal,
            media_type,
        )
        .await
        .ok()?;
        grants.first().map(|g| g.quality_profile_id)
    }

    /// Scheduled batch sync across all active users with a stored Plex token.
    pub async fn sync_all_plex_watchlists(
        &self,
        cancel: &CancellationToken,
    ) -> Result<PlexWatchlistSyncBatchResult, CoreError> {
        let wl_settings = self.get_settings().await?;
        if !wl_settings.plex_watchlist_sync_enabled {
            return Ok(PlexWatchlistSyncBatchResult {
                skipped_disabled: true,
                ..Default::default()
            });
        }

        let active_user_ids = self
            .external_auth_service()
            .list_active_provider_token_users("plex")
            .await?;

        let mut summary = PlexWatchlistSyncBatchResult::default();
        for user_id in active_user_ids {
            if cancel.is_cancelled() {
                break;
            }
            summary.users_processed += 1;
            match self
                .sync_plex_watchlist_for_user_with_cancel(user_id, cancel)
                .await
            {
                Ok(res) => {
                    if res.token_stale {
                        summary.users_token_stale += 1;
                    } else if res.skipped_reason.is_none() {
                        summary.users_succeeded += 1;
                        summary.total_synced_items += res.synced_items;
                        summary.total_pruned_items += res.pruned_items;
                        summary.total_auto_requested += res.auto_requested;
                    }
                }
                Err(err) => {
                    summary.users_failed += 1;
                    tracing::warn!(
                        user_id = %user_id,
                        error = %err,
                        "Plex Watchlist sync failed for user"
                    );
                }
            }
        }

        Ok(summary)
    }
}
