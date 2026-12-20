use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    media_external_ids, media_requests, settings as settings_entity, user_identities,
    user_request_quotas, user_watchlist_items, users,
};
use marquee_domain::{
    ExternalIdProvider, MediaType, QualityProfileId, RequestSource, UserId, WatchlistSource,
};
use marquee_integrations::{PlexWatchlistClient, PlexWatchlistError};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::WatchlistService;
use super::types::{PlexWatchlistSyncBatchResult, PlexWatchlistSyncUserResult};
use crate::auth::load_principal_conn;
use crate::error::CoreError;
use crate::events::DomainEvent;
use crate::external_auth::plex_identity_token_aad;
use crate::requests::CreateRequestInput;

const INSTANCE_CLIENT_ID_SETTING_KEY: &str = "auth.plex_client_id";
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

fn update_token_stale_flag(existing: Option<&str>, token_stale: bool) -> Option<String> {
    let mut map: Map<String, Value> = existing
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if token_stale {
        map.insert("token_stale".to_string(), Value::Bool(true));
    } else {
        map.remove("token_stale");
    }
    if map.is_empty() {
        None
    } else {
        serde_json::to_string(&Value::Object(map)).ok()
    }
}

fn metadata_has_token_stale(raw: Option<&str>) -> bool {
    raw.and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("token_stale").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn tmdb_provider_for(media_type: MediaType) -> ExternalIdProvider {
    match media_type {
        MediaType::Movie => ExternalIdProvider::TmdbMovie,
        MediaType::Series | MediaType::Anime => ExternalIdProvider::TmdbTv,
    }
}

impl WatchlistService {
    fn plex_watchlist_client(&self) -> PlexWatchlistClient {
        let client = PlexWatchlistClient::new(self.http.clone(), self.http_resilience.clone());
        match &self.plex_discover_base_url {
            Some(base) => client.with_base_url(base),
            None => client,
        }
    }

    async fn resolve_instance_client_id(&self) -> String {
        settings_entity::Entity::find_by_id(INSTANCE_CLIENT_ID_SETTING_KEY)
            .one(self.db.read().conn())
            .await
            .ok()
            .flatten()
            .map(|r| r.value_text.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "marquee-watchlist".to_string())
    }

    async fn set_plex_token_stale(&self, identity_id: i64, stale: bool) -> Result<(), CoreError> {
        self.db
            .write_tx(|tx| {
                Box::pin(async move {
                    if let Some(ident) = user_identities::Entity::find_by_id(identity_id)
                        .one(tx)
                        .await?
                    {
                        let next_meta =
                            update_token_stale_flag(ident.metadata_json.as_deref(), stale);
                        if ident.metadata_json != next_meta {
                            let mut active: user_identities::ActiveModel = ident.into();
                            active.metadata_json = Set(next_meta);
                            active.updated_at = Set(Utc::now().fixed_offset());
                            active.update(tx).await?;
                        }
                    }
                    Ok::<(), CoreError>(())
                })
            })
            .await
    }

    /// Syncs a single user's Plex Discover Watchlist (`source = 'plex'`) without touching any
    /// `source = 'local'` bookmarks, and optionally triggers auto-requests for unowned items when
    /// the user has enabled `plex_auto_request_movies` / `plex_auto_request_tv`.
    pub async fn sync_plex_watchlist_for_user(
        &self,
        user_id: UserId,
    ) -> Result<PlexWatchlistSyncUserResult, CoreError> {
        let uid_str = user_id.to_string();
        let conn = self.db.read().conn();

        let Some(ident) = user_identities::Entity::find()
            .filter(user_identities::Column::UserId.eq(&uid_str))
            .filter(user_identities::Column::Provider.eq("plex"))
            .one(conn)
            .await?
        else {
            return Ok(PlexWatchlistSyncUserResult {
                user_id,
                synced_items: 0,
                pruned_items: 0,
                skipped_unmatched: 0,
                auto_requested: 0,
                token_stale: false,
                skipped_reason: Some("no_plex_identity".to_string()),
            });
        };

        let Some(enc_token) = ident
            .access_token_enc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(PlexWatchlistSyncUserResult {
                user_id,
                synced_items: 0,
                pruned_items: 0,
                skipped_unmatched: 0,
                auto_requested: 0,
                token_stale: false,
                skipped_reason: Some("no_plex_token".to_string()),
            });
        };

        let aad = plex_identity_token_aad(ident.id);
        let plex_token = match self.secret_key.decrypt_with_aad(enc_token, aad.as_bytes()) {
            Ok(tok) => tok,
            Err(err) => {
                tracing::warn!(
                    user_id = %uid_str,
                    error = %err,
                    "Failed decrypting stored Plex token; marking token stale"
                );
                let _ = self.set_plex_token_stale(ident.id, true).await;
                return Ok(PlexWatchlistSyncUserResult {
                    user_id,
                    synced_items: 0,
                    pruned_items: 0,
                    skipped_unmatched: 0,
                    auto_requested: 0,
                    token_stale: true,
                    skipped_reason: Some("token_decrypt_failed".to_string()),
                });
            }
        };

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

        let client_id = self.resolve_instance_client_id().await;
        let plex_client = self.plex_watchlist_client();

        // External HTTP calls run strictly outside any DB write transaction.
        let raw_entries = match plex_client.fetch_watchlist(&plex_token, &client_id).await {
            Ok(entries) => entries,
            Err(PlexWatchlistError::Unauthorized(_)) => {
                tracing::info!(
                    user_id = %uid_str,
                    "Plex Discover returned 401/403 during watchlist sync; marking token stale"
                );
                let _ = self.set_plex_token_stale(ident.id, true).await;
                return Ok(PlexWatchlistSyncUserResult {
                    user_id,
                    synced_items: 0,
                    pruned_items: 0,
                    skipped_unmatched: 0,
                    auto_requested: 0,
                    token_stale: true,
                    skipped_reason: Some("token_unauthorized".to_string()),
                });
            }
            Err(err) => {
                return Err(CoreError::External(err.to_string()));
            }
        };

        let now = Utc::now();
        let mut metadata_lookups = 0usize;
        let mut skipped_unmatched = 0usize;
        let mut deduped: BTreeMap<(MediaType, i32), ResolvedPlexWatchlistRow> = BTreeMap::new();

        for entry in raw_entries {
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

            if tmdb_id.is_none() && metadata_lookups < MAX_UNCACHED_METADATA_LOOKUPS {
                metadata_lookups += 1;
                match plex_client
                    .fetch_metadata_guids(&plex_token, &client_id, &entry.rating_key)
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
                        let _ = self.set_plex_token_stale(ident.id, true).await;
                        return Ok(PlexWatchlistSyncUserResult {
                            user_id,
                            synced_items: 0,
                            pruned_items: 0,
                            skipped_unmatched,
                            auto_requested: 0,
                            token_stale: true,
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
                        poster_url: entry.poster_url,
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

        let was_stale = metadata_has_token_stale(ident.metadata_json.as_deref());
        let ident_id = ident.id;
        let now_fixed = now.fixed_offset();

        // Single atomic write_tx: clear stale flag if needed, upsert `source = 'plex'` rows,
        // and prune removed Plex items without touching `source = 'local'` bookmarks.
        let pruned_items = self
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
                    if was_stale
                        && let Some(row) = user_identities::Entity::find_by_id(ident_id)
                            .one(tx)
                            .await?
                    {
                        let next_meta =
                            update_token_stale_flag(row.metadata_json.as_deref(), false);
                        let mut active: user_identities::ActiveModel = row.into();
                        active.metadata_json = Set(next_meta);
                        active.updated_at = Set(now_fixed);
                        active.update(tx).await?;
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

                    let pruned = if stale_ids.is_empty() {
                        0
                    } else {
                        user_watchlist_items::Entity::delete_many()
                            .filter(user_watchlist_items::Column::Id.is_in(stale_ids))
                            .exec(tx)
                            .await?
                            .rows_affected
                    };

                    Ok::<u64, CoreError>(pruned)
                })
            })
            .await?;

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });

        let auto_requested = self
            .process_plex_auto_requests(user_id, &resolved_items)
            .await;

        Ok(PlexWatchlistSyncUserResult {
            user_id,
            synced_items,
            pruned_items,
            skipped_unmatched,
            auto_requested,
            token_stale: false,
            skipped_reason: None,
        })
    }

    async fn process_plex_auto_requests(
        &self,
        user_id: UserId,
        synced_items: &[ResolvedPlexWatchlistRow],
    ) -> usize {
        if synced_items.is_empty() {
            return 0;
        }
        let Ok(req_settings) = self.requests.get_settings().await else {
            return 0;
        };
        if !req_settings.enabled {
            return 0;
        }

        let conn = self.db.read().conn();
        let uid_str = user_id.to_string();

        let Ok(Some(quota_row)) = user_request_quotas::Entity::find_by_id(&uid_str)
            .one(conn)
            .await
        else {
            return 0;
        };
        if !quota_row.plex_auto_request_movies && !quota_row.plex_auto_request_tv {
            return 0;
        }

        let Ok(Some(user_row)) = users::Entity::find_by_id(&uid_str).one(conn).await else {
            return 0;
        };
        if user_row.disabled {
            return 0;
        }
        let Ok(principal) = load_principal_conn(conn, &user_row).await else {
            return 0;
        };
        if !principal.has_permission("requests.create")
            && !principal.has_permission("requests.manage")
        {
            return 0;
        }

        // Resolve user's default granted quality profile per media type.
        let movie_profile_id = if quota_row.plex_auto_request_movies {
            self.default_granted_profile_id(&principal, MediaType::Movie)
                .await
        } else {
            None
        };
        let tv_profile_id = if quota_row.plex_auto_request_tv {
            self.default_granted_profile_id(&principal, MediaType::Series)
                .await
        } else {
            None
        };
        if movie_profile_id.is_none() && tv_profile_id.is_none() {
            return 0;
        }

        // Preload existing catalog TMDB IDs and all prior requests by this user so we skip
        // anything already in library or previously requested (including declined/cancelled).
        let tmdb_strings: Vec<String> = synced_items
            .iter()
            .map(|r| r.tmdb_id.to_string())
            .collect();
        let tmdb_ints: Vec<i32> = synced_items.iter().map(|r| r.tmdb_id).collect();

        let catalog_keys: HashSet<(String, String)> = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.is_in([
                ExternalIdProvider::TmdbMovie.as_str(),
                ExternalIdProvider::TmdbTv.as_str(),
            ]))
            .filter(media_external_ids::Column::ExternalId.is_in(tmdb_strings))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.provider, r.external_id))
            .collect();

        let prior_user_reqs: HashSet<(MediaType, i32)> = media_requests::Entity::find()
            .filter(media_requests::Column::UserId.eq(&uid_str))
            .filter(media_requests::Column::TmdbId.is_in(tmdb_ints))
            .all(conn)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| MediaType::from_str(&r.media_type).ok().map(|mt| (mt, r.tmdb_id)))
            .collect();

        let mut movie_quota_exhausted = false;
        let mut tv_quota_exhausted = false;
        let mut created_count = 0usize;

        for item in synced_items {
            let (profile_id, quota_exhausted) = match item.media_type {
                MediaType::Movie => (movie_profile_id, &mut movie_quota_exhausted),
                MediaType::Series | MediaType::Anime => (tv_profile_id, &mut tv_quota_exhausted),
            };
            let Some(quality_profile_id) = profile_id else {
                continue;
            };
            if *quota_exhausted {
                continue;
            }
            let provider = tmdb_provider_for(item.media_type);
            if catalog_keys.contains(&(provider.as_str().to_string(), item.tmdb_id.to_string())) {
                continue;
            }
            if prior_user_reqs.contains(&(item.media_type, item.tmdb_id)) {
                continue;
            }

            let is_tv = matches!(item.media_type, MediaType::Series | MediaType::Anime);
            let input = CreateRequestInput {
                media_type: item.media_type,
                tmdb_id: item.tmdb_id,
                tvdb_id: item.tvdb_id,
                imdb_id: item.imdb_id.clone(),
                title: Some(item.title.clone()),
                year: item.year,
                poster_url: item.poster_url.clone(),
                quality_profile_id,
                target_library_id: None,
                seasons: Vec::new(),
                all_seasons: is_tv,
                monitor_future_seasons: is_tv,
                note: None,
                source: RequestSource::PlexWatchlist,
            };

            match self.requests.create_request(&principal, input).await {
                Ok(_) => {
                    created_count += 1;
                }
                Err(CoreError::TooManyRequests(_)) => {
                    *quota_exhausted = true;
                }
                Err(CoreError::Conflict(_)) => {}
                Err(err) => {
                    tracing::debug!(
                        user_id = %uid_str,
                        tmdb_id = item.tmdb_id,
                        media_type = item.media_type.as_str(),
                        error = %err,
                        "Skipped Plex Watchlist auto-request"
                    );
                }
            }
        }

        created_count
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
        let req_settings = self.requests.get_settings().await?;
        if !req_settings.plex_watchlist_sync_enabled {
            return Ok(PlexWatchlistSyncBatchResult {
                skipped_disabled: true,
                ..Default::default()
            });
        }

        let conn = self.db.read().conn();
        let plex_idents = user_identities::Entity::find()
            .filter(user_identities::Column::Provider.eq("plex"))
            .filter(user_identities::Column::AccessTokenEnc.is_not_null())
            .all(conn)
            .await?;

        if plex_idents.is_empty() {
            return Ok(PlexWatchlistSyncBatchResult::default());
        }

        let user_ids: Vec<String> = plex_idents.iter().map(|i| i.user_id.clone()).collect();
        let active_users: HashSet<String> = users::Entity::find()
            .filter(users::Column::Id.is_in(user_ids))
            .filter(users::Column::Disabled.eq(false))
            .all(conn)
            .await?
            .into_iter()
            .map(|u| u.id)
            .collect();

        let mut summary = PlexWatchlistSyncBatchResult::default();
        for ident in plex_idents {
            if cancel.is_cancelled() {
                break;
            }
            if !active_users.contains(&ident.user_id) {
                continue;
            }
            let Ok(user_id) = ident.user_id.parse::<UserId>() else {
                continue;
            };
            summary.users_processed += 1;
            match self.sync_plex_watchlist_for_user(user_id).await {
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
