//! Local user watchlist CRUD, multi-source deduplication, and library/request status hydration.
//!
//! Owns `WatchlistService` local bookmark operations (`list_watchlist`, `add_local`, `remove_local`,
//! status lookup) over `user_watchlist_items`. Does *not* own Plex/MDBList/Trakt sync adapters
//! (`watchlist::{plex_sync,mdblist_sync,trakt_sync}`) or auto-request fulfillment (`watchlist::auto_request`).
//! Invariants: reads use `ReadDb`; optional TMDB metadata enrichment runs outside `write_tx`;
//! sidecar never queries Core IAM/identity tables directly.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use marquee_db::entities::{
    media_external_ids, media_requests, user_watchlist_items, version_targets,
};
use marquee_db::{PageRequest, Paginated, acquire_tx_advisory_locks};
use marquee_domain::{
    ExternalIdProvider, MediaItemId, MediaRequestId, MediaType, QualityProfileId, RequestStatus,
    UserId, WatchlistSource,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, ExprTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

use super::WatchlistService;
use super::types::{AddWatchlistItemInput, WatchlistItemView};
use crate::error::CoreError;
use crate::events::DomainEvent;

const MAX_TITLE_CHARS: usize = 512;
const MAX_IMDB_CHARS: usize = 32;
const MAX_LOCAL_WATCHLIST_ITEMS: u64 = 2_000;

use crate::sanitize_poster_url;

fn status_display_rank(status: RequestStatus) -> u8 {
    match status {
        RequestStatus::Available => 5,
        RequestStatus::PartiallyAvailable => 4,
        RequestStatus::Processing => 3,
        RequestStatus::Approved => 2,
        RequestStatus::Pending => 1,
        RequestStatus::Failed => 0,
        RequestStatus::Declined | RequestStatus::Cancelled | RequestStatus::Archived => 0,
    }
}

struct MergedWatchlistRow {
    media_type: MediaType,
    tmdb_id: i32,
    tvdb_id: Option<i32>,
    imdb_id: Option<String>,
    title: String,
    year: Option<i32>,
    poster_url: Option<String>,
    sources: Vec<WatchlistSource>,
    added_at: DateTime<Utc>,
}

impl WatchlistService {
    /// Paginated user watchlist (`ReadDb` only), deduplicating `(media_type, tmdb_id)` across
    /// `local` and `plex` rows and cross-referencing local catalog availability and user requests.
    pub async fn list_watchlist(
        &self,
        user_id: UserId,
        page: PageRequest,
    ) -> Result<Paginated<WatchlistItemView>, CoreError> {
        let conn = self.db.read().conn();
        let page = page.normalized();
        let uid_str = user_id.to_string();

        let total_groups: Vec<(String, i32)> = user_watchlist_items::Entity::find()
            .select_only()
            .column(user_watchlist_items::Column::MediaType)
            .column(user_watchlist_items::Column::TmdbId)
            .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
            .group_by(user_watchlist_items::Column::MediaType)
            .group_by(user_watchlist_items::Column::TmdbId)
            .into_tuple()
            .all(conn)
            .await?;
        let total = total_groups.len() as u64;
        if total == 0 {
            return Ok(Paginated::new(Vec::new(), page, 0));
        }

        let page_keys: Vec<(String, i32)> = user_watchlist_items::Entity::find()
            .select_only()
            .column(user_watchlist_items::Column::MediaType)
            .column(user_watchlist_items::Column::TmdbId)
            .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
            .group_by(user_watchlist_items::Column::MediaType)
            .group_by(user_watchlist_items::Column::TmdbId)
            .order_by_desc(Expr::col(user_watchlist_items::Column::AddedAt).max())
            .order_by_desc(Expr::col(user_watchlist_items::Column::Id).max())
            .limit(page.page_size)
            .offset(page.offset)
            .into_tuple()
            .all(conn)
            .await?;

        if page_keys.is_empty() {
            return Ok(Paginated::new(Vec::new(), page, total));
        }

        let tmdb_ids: Vec<i32> = page_keys
            .iter()
            .map(|(_, tid)| *tid)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let key_set: HashSet<(String, i32)> = page_keys.iter().cloned().collect();
        let mut rows = Vec::new();
        for chunk in tmdb_ids.chunks(500) {
            let chunk_rows = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                .filter(user_watchlist_items::Column::TmdbId.is_in(chunk.to_vec()))
                .order_by_desc(user_watchlist_items::Column::AddedAt)
                .order_by_desc(user_watchlist_items::Column::Id)
                .all(conn)
                .await?;
            rows.extend(
                chunk_rows
                    .into_iter()
                    .filter(|r| key_set.contains(&(r.media_type.clone(), r.tmdb_id))),
            );
        }

        let merged = merge_watchlist_rows(rows);
        let hydrated = hydrate_watchlist_items(conn, user_id, merged).await?;
        Ok(Paginated::new(hydrated, page, total))
    }

    /// Adds or updates a local (`source = 'local'`) watchlist entry for `user_id`.
    /// When `title`, `year`, or `poster_url` are omitted and TMDB is configured, fetches
    /// metadata outside the DB write transaction.
    pub async fn add_local(
        &self,
        user_id: UserId,
        input: AddWatchlistItemInput,
    ) -> Result<WatchlistItemView, CoreError> {
        if input.tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }

        let mut title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_TITLE_CHARS).collect::<String>());
        let mut year = input.year;
        let mut poster_url = sanitize_poster_url(input.poster_url.as_deref());
        let mut tvdb_id = input.tvdb_id;
        let mut imdb_id = input
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(MAX_IMDB_CHARS).collect::<String>());

        // Best-effort TMDB enrichment outside any write transaction.
        if (title.is_none() || poster_url.is_none() || year.is_none())
            && let Ok(client) = self.settings.tmdb_client().await
        {
            match input.media_type {
                MediaType::Movie => {
                    if let Ok(details) = client.movie_details(input.tmdb_id).await {
                        if title.is_none() && !details.title.trim().is_empty() {
                            title = Some(
                                details.title.trim().chars().take(MAX_TITLE_CHARS).collect(),
                            );
                        }
                        if year.is_none() {
                            year = details.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(details.poster_url.as_deref()) {
                            poster_url = Some(tmdb_poster);
                        }
                        if imdb_id.is_none() {
                            imdb_id = details.imdb_id;
                        }
                    }
                }
                MediaType::Series | MediaType::Anime => {
                    if let Ok(details) = client.tv_details(input.tmdb_id).await {
                        if title.is_none() && !details.title.trim().is_empty() {
                            title = Some(
                                details.title.trim().chars().take(MAX_TITLE_CHARS).collect(),
                            );
                        }
                        if year.is_none() {
                            year = details.year;
                        }
                        if let Some(tmdb_poster) = sanitize_poster_url(details.poster_url.as_deref()) {
                            poster_url = Some(tmdb_poster);
                        }
                        if tvdb_id.is_none() {
                            tvdb_id = details.tvdb_id;
                        }
                        if imdb_id.is_none() {
                            imdb_id = details.imdb_id;
                        }
                    }
                }
            }
        }

        // Fall back to local catalog if item is already in library and title wasn't supplied.
        if title.is_none() {
            let conn = self.db.read().conn();
            let provider = ExternalIdProvider::tmdb_for(input.media_type);
            if let Some(ext) = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
                .filter(media_external_ids::Column::ExternalId.eq(input.tmdb_id.to_string()))
                .one(conn)
                .await?
                && let Some(item) = marquee_db::entities::media_items::Entity::find_by_id(
                    ext.media_item_id,
                )
                .one(conn)
                .await?
            {
                title = Some(item.title);
                if year.is_none() {
                    year = item.year;
                }
                if poster_url.is_none() {
                    poster_url = item.poster_url;
                }
            }
        }

        let resolved_title = title.ok_or_else(|| {
            CoreError::validation(
                "title is required when TMDB metadata cannot be resolved",
                Some("title"),
            )
        })?;

        let now = Utc::now().fixed_offset();
        let uid_str = user_id.to_string();
        let mt_str = input.media_type.as_str().to_string();

        self.db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let mt_str = mt_str.clone();
                let resolved_title = resolved_title.clone();
                let poster_url = poster_url.clone();
                let imdb_id = imdb_id.clone();
                Box::pin(async move {
                    let lock_key = format!("marquee:watchlist:local:{uid_str}");
                    acquire_tx_advisory_locks(tx, &[lock_key.as_str()]).await?;

                    let already_exists = user_watchlist_items::Entity::find()
                        .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                        .filter(user_watchlist_items::Column::MediaType.eq(&mt_str))
                        .filter(user_watchlist_items::Column::TmdbId.eq(input.tmdb_id))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::Local.as_str()),
                        )
                        .one(tx)
                        .await?
                        .is_some();
                    if !already_exists {
                        let count = user_watchlist_items::Entity::find()
                            .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                            .filter(
                                user_watchlist_items::Column::Source
                                    .eq(WatchlistSource::Local.as_str()),
                            )
                            .count(tx)
                            .await?;
                        if count >= MAX_LOCAL_WATCHLIST_ITEMS {
                            return Err(CoreError::BadRequest(format!(
                                "Watchlist limit reached (maximum {MAX_LOCAL_WATCHLIST_ITEMS} local bookmarks)"
                            )));
                        }
                    }

                    let model = user_watchlist_items::ActiveModel {
                        user_id: Set(uid_str),
                        media_type: Set(mt_str),
                        tmdb_id: Set(input.tmdb_id),
                        tvdb_id: Set(tvdb_id),
                        imdb_id: Set(imdb_id),
                        title: Set(resolved_title),
                        year: Set(year),
                        poster_url: Set(poster_url),
                        source: Set(WatchlistSource::Local.as_str().to_string()),
                        external_rating_key: Set(None),
                        added_at: Set(now),
                        synced_at: Set(None),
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
                                user_watchlist_items::Column::AddedAt,
                            ])
                            .to_owned(),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(())
                })
            })
            .await?;

        self.events.publish(DomainEvent::WatchlistUpdated { user_id });

        // Hydrate the saved entry (including any sibling 'plex' source row) via ReadDb.
        let conn = self.db.read().conn();
        let rows = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(user_id.to_string()))
            .filter(user_watchlist_items::Column::MediaType.eq(input.media_type.as_str()))
            .filter(user_watchlist_items::Column::TmdbId.eq(input.tmdb_id))
            .order_by_desc(user_watchlist_items::Column::AddedAt)
            .all(conn)
            .await?;

        let merged = merge_watchlist_rows(rows);
        let mut hydrated = hydrate_watchlist_items(conn, user_id, merged).await?;
        hydrated.pop().ok_or_else(|| {
            CoreError::Internal(anyhow::anyhow!(
                "Watchlist item vanished immediately after upsert"
            ))
        })
    }

    /// Removes the local (`source = 'local'`) watchlist entry for `(user_id, media_type, tmdb_id)`.
    pub async fn remove_local(
        &self,
        user_id: UserId,
        media_type: MediaType,
        tmdb_id: i32,
    ) -> Result<bool, CoreError> {
        if tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }

        let uid_str = user_id.to_string();
        let mt_str = media_type.as_str().to_string();
        let deleted = self
            .db
            .write_tx(|tx| {
                let uid_str = uid_str.clone();
                let mt_str = mt_str.clone();
                Box::pin(async move {
                    let res = user_watchlist_items::Entity::delete_many()
                        .filter(user_watchlist_items::Column::UserId.eq(uid_str))
                        .filter(user_watchlist_items::Column::MediaType.eq(mt_str))
                        .filter(user_watchlist_items::Column::TmdbId.eq(tmdb_id))
                        .filter(
                            user_watchlist_items::Column::Source
                                .eq(WatchlistSource::Local.as_str()),
                        )
                        .exec(tx)
                        .await?;
                    Ok::<_, CoreError>(res.rows_affected > 0)
                })
            })
            .await?;

        if deleted {
            self.events.publish(DomainEvent::WatchlistUpdated { user_id });
        }
        Ok(deleted)
    }

    /// Batch membership check (`ReadDb` only) for Discover / Media Detail hydration.
    pub async fn contains_map(
        &self,
        user_id: UserId,
        items: &[(MediaType, i32)],
    ) -> Result<HashSet<(MediaType, i32)>, CoreError> {
        if items.is_empty() {
            return Ok(HashSet::new());
        }
        let tmdb_ids: Vec<i32> = items
            .iter()
            .map(|(_, id)| *id)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let requested: HashSet<(MediaType, i32)> = items.iter().copied().collect();

        let mut present = HashSet::new();
        let uid_str = user_id.to_string();
        for chunk in tmdb_ids.chunks(500) {
            let rows = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.eq(&uid_str))
                .filter(user_watchlist_items::Column::TmdbId.is_in(chunk.to_vec()))
                .all(self.db.read().conn())
                .await?;
            for row in rows {
                if let Ok(mt) = MediaType::from_str(&row.media_type)
                    && requested.contains(&(mt, row.tmdb_id))
                {
                    present.insert((mt, row.tmdb_id));
                }
            }
        }
        Ok(present)
    }
}

fn merge_watchlist_rows(rows: Vec<user_watchlist_items::Model>) -> Vec<MergedWatchlistRow> {
    let mut index_by_key: HashMap<(MediaType, i32), usize> = HashMap::new();
    let mut merged: Vec<MergedWatchlistRow> = Vec::new();

    for row in rows {
        let Ok(mt) = MediaType::from_str(&row.media_type) else {
            continue;
        };
        let Ok(src) = WatchlistSource::from_str(&row.source) else {
            continue;
        };
        let added_at = row.added_at.with_timezone(&Utc);
        let key = (mt, row.tmdb_id);
        if let Some(&idx) = index_by_key.get(&key) {
            let entry = &mut merged[idx];
            if !entry.sources.contains(&src) {
                entry.sources.push(src);
            }
            if added_at > entry.added_at {
                entry.added_at = added_at;
            }
            if entry.tvdb_id.is_none() {
                entry.tvdb_id = row.tvdb_id;
            }
            if entry.imdb_id.is_none() {
                entry.imdb_id = row.imdb_id;
            }
            if entry.year.is_none() {
                entry.year = row.year;
            }
            if entry.poster_url.is_none() {
                entry.poster_url = row.poster_url;
            }
        } else {
            index_by_key.insert(key, merged.len());
            merged.push(MergedWatchlistRow {
                media_type: mt,
                tmdb_id: row.tmdb_id,
                tvdb_id: row.tvdb_id,
                imdb_id: row.imdb_id,
                title: row.title,
                year: row.year,
                poster_url: row.poster_url,
                sources: vec![src],
                added_at,
            });
        }
    }

    // Keep consistent source ordering (`local`, then `plex`, then `mdblist`, then `trakt`).
    for entry in &mut merged {
        entry.sources.sort_by_key(|s| match s {
            WatchlistSource::Local => 0,
            WatchlistSource::Plex => 1,
            WatchlistSource::MdbList => 2,
            WatchlistSource::Trakt => 3,
        });
    }
    merged
}

async fn hydrate_watchlist_items<C: ConnectionTrait>(
    conn: &C,
    user_id: UserId,
    items: Vec<MergedWatchlistRow>,
) -> Result<Vec<WatchlistItemView>, CoreError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let tmdb_id_strings: Vec<String> = items
        .iter()
        .map(|i| i.tmdb_id.to_string())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let tmdb_ids_i32: Vec<i32> = items
        .iter()
        .map(|i| i.tmdb_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // 1. Cross-reference local catalog via media_external_ids.
    let ext_rows = media_external_ids::Entity::find()
        .filter(media_external_ids::Column::Provider.is_in([
            ExternalIdProvider::TmdbMovie.as_str(),
            ExternalIdProvider::TmdbTv.as_str(),
        ]))
        .filter(media_external_ids::Column::ExternalId.is_in(tmdb_id_strings))
        .all(conn)
        .await?;

    let mut media_item_by_ext: HashMap<(String, String), i64> = HashMap::new();
    let mut matched_media_ids: Vec<i64> = Vec::new();
    for ext in ext_rows {
        media_item_by_ext.insert((ext.provider, ext.external_id), ext.media_item_id);
        matched_media_ids.push(ext.media_item_id);
    }
    matched_media_ids.sort_unstable();
    matched_media_ids.dedup();

    // 2. Load available profile IDs for matched media items.
    let mut available_profiles_by_item: HashMap<i64, BTreeSet<i64>> = HashMap::new();
    if !matched_media_ids.is_empty() {
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.is_in(matched_media_ids))
            .all(conn)
            .await?;
        for vt in targets {
            let has_media = vt.file_count > 0 || vt.available_episode_count > 0;
            if has_media
                && let Some(pid) = vt.quality_profile_id
            {
                available_profiles_by_item
                    .entry(vt.media_item_id)
                    .or_default()
                    .insert(pid);
            }
        }
    }

    // 3. Cross-reference this user's requests on these TMDB IDs.
    let req_rows = media_requests::Entity::find()
        .filter(media_requests::Column::UserId.eq(user_id.to_string()))
        .filter(media_requests::Column::TmdbId.is_in(tmdb_ids_i32))
        .order_by_desc(media_requests::Column::CreatedAt)
        .all(conn)
        .await?;

    let mut best_req_by_key: HashMap<(MediaType, i32), (RequestStatus, MediaRequestId)> =
        HashMap::new();
    for req in req_rows {
        let Ok(mt) = MediaType::from_str(&req.media_type) else {
            continue;
        };
        let Ok(status) = RequestStatus::from_str(&req.status) else {
            continue;
        };
        if !status.is_active() {
            continue;
        }
        let key = (mt, req.tmdb_id);
        let replace = match best_req_by_key.get(&key) {
            None => true,
            Some((existing, _)) => status_display_rank(status) > status_display_rank(*existing),
        };
        if replace {
            best_req_by_key.insert(key, (status, MediaRequestId::new(req.id)));
        }
    }

    Ok(items
        .into_iter()
        .map(|item| {
            let provider = ExternalIdProvider::tmdb_for(item.media_type);
            let media_item_id = media_item_by_ext
                .get(&(provider.as_str().to_string(), item.tmdb_id.to_string()))
                .copied();
            let available_profile_ids = media_item_id
                .and_then(|mid| available_profiles_by_item.get(&mid))
                .map(|set| set.iter().copied().map(QualityProfileId::new).collect())
                .unwrap_or_default();
            let (request_status, request_id) = best_req_by_key
                .get(&(item.media_type, item.tmdb_id))
                .copied()
                .map(|(s, id)| (Some(s), Some(id)))
                .unwrap_or((None, None));
            WatchlistItemView {
                media_type: item.media_type,
                tmdb_id: item.tmdb_id,
                tvdb_id: item.tvdb_id,
                imdb_id: item.imdb_id,
                title: item.title,
                year: item.year,
                poster_url: item.poster_url,
                sources: item.sources,
                added_at: item.added_at,
                in_library: media_item_id.is_some(),
                media_item_id: media_item_id.map(MediaItemId::new),
                available_profile_ids,
                request_status,
                request_id,
            }
        })
        .collect())
}
