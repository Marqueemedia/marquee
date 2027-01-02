//! Strictly read-only (`ReadDb`) Movie Night Matchmaker queries and deck builder.
//!
//! Owns [`user_shares_watch_profile`], [`ReadModelService::list_matchmaker_household_users`],
//! [`ReadModelService::matchmaker_watchlist_overlap`], and
//! [`ReadModelService::build_matchmaker_deck`].
//! Does *not* own ephemeral swipe-room state or SSE broadcasts (`crate::matchmaker`).
//! Invariants: all queries target `DbPools::read()`; enforces household privacy consent
//! (`share_watch_profile_in_household`, default `true`) for every non-self participant; excludes
//! every title watched (`play_count > 0`) by any selected user.

use std::collections::{BTreeSet, HashMap, HashSet};

use marquee_db::entities::{
    genres, import_list_items, import_lists, media_external_ids, media_item_genres,
    media_ratings, media_watch_state, user_watchlist_items, users, version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaItemId, UserId};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use sea_orm::sea_query::Expr;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{IN_CHUNK_SIZE, ReadModelService, fetch_media_items_by_ids};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

const MIN_OVERLAP_USERS: usize = 2;
const MAX_OVERLAP_USERS: usize = 6;
const MIN_DECK_USERS: usize = 1;
const MAX_DECK_USERS: usize = 8;
const DEFAULT_OVERLAP_LIMIT: usize = 30;
const MAX_OVERLAP_LIMIT: usize = 50;
const MIN_DECK_SIZE: usize = 5;
const MAX_DECK_SIZE: usize = 25;

/// Returns whether a user allows their watchlist and watch history to participate in household
/// Movie Night Matchmaker queries. Defaults to `true` unless explicitly set to `false`.
pub fn user_shares_watch_profile(preferences_json: &str) -> bool {
    serde_json::from_str::<Value>(preferences_json)
        .ok()
        .and_then(|v| v.get("share_watch_profile_in_household").and_then(Value::as_bool))
        .unwrap_or(true)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerHouseholdUser {
    pub user_id: UserId,
    pub username: String,
    pub is_self: bool,
    pub share_watch_profile_in_household: bool,
    pub watchlist_count: u64,
}

#[derive(Debug, Clone, Default)]
pub struct MatchmakerOverlapQuery {
    pub user_ids: Vec<UserId>,
    pub media_type: Option<String>,
    pub available_only: bool,
    pub max_runtime_mins: Option<i32>,
    pub genre: Option<String>,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerOverlapItem {
    pub media_type: String,
    pub tmdb_id: i32,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub runtime_mins: Option<i32>,
    pub genres: Vec<String>,
    pub imdb_rating: Option<f64>,
    pub tmdb_rating: Option<f64>,
    pub is_available_now: bool,
    pub media_item_id: Option<MediaItemId>,
    pub shared_user_ids: Vec<UserId>,
    pub shared_usernames: Vec<String>,
    pub shared_user_count: u32,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchmakerOverlapResponseView {
    pub participants: Vec<MatchmakerHouseholdUser>,
    pub items: Vec<MatchmakerOverlapItem>,
}

fn normalize_media_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tv" | "series" | "anime" => "tv",
        _ => "movie",
    }
}

fn parse_optional_media_type_filter(raw: Option<&str>) -> Result<Option<&'static str>, CoreError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    match trimmed.to_ascii_lowercase().as_str() {
        "all" | "any" => Ok(None),
        "movie" | "movies" => Ok(Some("movie")),
        "tv" | "series" | "anime" => Ok(Some("tv")),
        other => Err(CoreError::validation(
            format!("Invalid media_type filter '{other}' (expected movie, tv, or all)"),
            Some("media_type"),
        )),
    }
}

fn best_rating_sort_key(imdb: Option<f64>, tmdb: Option<f64>) -> i64 {
    (imdb.or(tmdb).unwrap_or(0.0) * 100.0).round() as i64
}

fn dedup_with_actor(actor_id: UserId, requested: &[UserId]) -> Vec<UserId> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(requested.len() + 1);
    if seen.insert(actor_id) {
        out.push(actor_id);
    }
    for &uid in requested {
        if seen.insert(uid) {
            out.push(uid);
        }
    }
    out
}

#[derive(Default)]
struct CandidateMeta {
    title: String,
    year: Option<i32>,
    overview: Option<String>,
    poster_url: Option<String>,
    tmdb_rating: Option<f64>,
    user_ids: BTreeSet<UserId>,
    from_watchlist: bool,
    from_personal_list: bool,
}

#[derive(Default)]
struct LocalCatalogInfo {
    media_item_id: i64,
    title: String,
    year: Option<i32>,
    overview: Option<String>,
    poster_url: Option<String>,
    backdrop_url: Option<String>,
    runtime_mins: Option<i32>,
    imdb_rating: Option<f64>,
    tmdb_rating: Option<f64>,
    is_available_now: bool,
    genres: Vec<String>,
}

impl ReadModelService {
    /// Lists active household users eligible for Movie Night Matchmaker (the caller plus every
    /// active user who has not opted out via `share_watch_profile_in_household = false`).
    pub async fn list_matchmaker_household_users(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<Vec<MatchmakerHouseholdUser>, CoreError> {
        let conn = self.db.read().conn();
        let all_users = users::Entity::find()
            .filter(users::Column::Disabled.eq(false))
            .order_by_asc(users::Column::Username)
            .all(conn)
            .await?;

        let actor_str = actor.user_id.to_string();
        let mut eligible = Vec::new();
        for u in all_users {
            let is_self = u.id == actor_str;
            let shares = user_shares_watch_profile(&u.preferences_json);
            if !is_self && !shares {
                continue;
            }
            let Ok(uid) = u.id.parse::<UserId>() else {
                continue;
            };
            eligible.push((uid, u.username, is_self, shares));
        }

        let counts = self
            .count_user_matchmaker_items(
                &eligible.iter().map(|(uid, _, _, _)| *uid).collect::<Vec<_>>(),
            )
            .await?;

        let mut out: Vec<MatchmakerHouseholdUser> = eligible
            .into_iter()
            .map(|(uid, username, is_self, shares)| MatchmakerHouseholdUser {
                user_id: uid,
                username,
                is_self,
                share_watch_profile_in_household: shares,
                watchlist_count: counts.get(&uid).copied().unwrap_or(0),
            })
            .collect();
        out.sort_by(|a, b| {
            b.is_self
                .cmp(&a.is_self)
                .then_with(|| a.username.to_ascii_lowercase().cmp(&b.username.to_ascii_lowercase()))
        });
        Ok(out)
    }

    /// Computes unwatched watchlist + personal-list overlap across 2–6 opted-in household users.
    pub async fn matchmaker_watchlist_overlap(
        &self,
        actor: &AuthPrincipal,
        query: &MatchmakerOverlapQuery,
    ) -> Result<MatchmakerOverlapResponseView, CoreError> {
        let mt_filter = parse_optional_media_type_filter(query.media_type.as_deref())?;
        if let Some(max_rt) = query.max_runtime_mins
            && !(1..=1000).contains(&max_rt)
        {
            return Err(CoreError::validation(
                "max_runtime_mins must be between 1 and 1000",
                Some("max_runtime_mins"),
            ));
        }
        let genre_filter = query
            .genre
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());

        let selected_ids = dedup_with_actor(actor.user_id, &query.user_ids);
        if !(MIN_OVERLAP_USERS..=MAX_OVERLAP_USERS).contains(&selected_ids.len()) {
            return Err(CoreError::validation(
                format!(
                    "Select between {MIN_OVERLAP_USERS} and {MAX_OVERLAP_USERS} household users (including yourself)"
                ),
                Some("user_ids"),
            ));
        }

        let participants = self
            .validate_and_load_participants(actor.user_id, &selected_ids)
            .await?;
        let username_by_id: HashMap<UserId, String> = participants
            .iter()
            .map(|p| (p.user_id, p.username.clone()))
            .collect();

        let watched_keys = self.load_watched_tmdb_keys_for_users(&selected_ids).await?;
        let candidates = self.load_candidate_items_for_users(&selected_ids).await?;

        let limit = if query.limit == 0 {
            DEFAULT_OVERLAP_LIMIT
        } else {
            (query.limit as usize).clamp(1, MAX_OVERLAP_LIMIT)
        };

        let shared_entries: Vec<((String, i32), CandidateMeta)> = candidates
            .into_iter()
            .filter(|(key, meta)| meta.user_ids.len() >= 2 && !watched_keys.contains(key))
            .filter(|((mt, _), _)| mt_filter.is_none_or(|f| mt == f))
            .collect();

        let local_map = self
            .load_local_catalog_by_tmdb_keys(
                &shared_entries.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            )
            .await?;

        let mut result_items: Vec<MatchmakerOverlapItem> = Vec::new();
        for ((mt, tid), meta) in shared_entries {
            let local = local_map.get(&(mt.clone(), tid));
            let item = build_overlap_item(mt, tid, &meta, local, &username_by_id);
            if !item_matches_filters(
                &item,
                query.available_only,
                query.max_runtime_mins,
                genre_filter.as_deref(),
            ) {
                continue;
            }
            result_items.push(item);
        }

        sort_overlap_items(&mut result_items);
        result_items.truncate(limit);

        Ok(MatchmakerOverlapResponseView {
            participants,
            items: result_items,
        })
    }

    /// Builds a swipe-room card deck seeded from household watchlist overlap (or the host's own
    /// unwatched watchlist) and topped up with unwatched available server titles matching filters.
    #[allow(clippy::too_many_arguments)]
    pub async fn build_matchmaker_deck(
        &self,
        actor: &AuthPrincipal,
        seed_user_ids: &[UserId],
        media_type: Option<&str>,
        available_only: bool,
        max_runtime_mins: Option<i32>,
        genre: Option<&str>,
        deck_size: usize,
    ) -> Result<(Vec<MatchmakerHouseholdUser>, Vec<MatchmakerOverlapItem>), CoreError> {
        let mt_filter = parse_optional_media_type_filter(media_type)?;
        if let Some(max_rt) = max_runtime_mins
            && !(1..=1000).contains(&max_rt)
        {
            return Err(CoreError::validation(
                "max_runtime_mins must be between 1 and 1000",
                Some("max_runtime_mins"),
            ));
        }
        let genre_filter = genre
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase());
        let target_len = deck_size.clamp(MIN_DECK_SIZE, MAX_DECK_SIZE);

        let selected_ids = dedup_with_actor(actor.user_id, seed_user_ids);
        if !(MIN_DECK_USERS..=MAX_DECK_USERS).contains(&selected_ids.len()) {
            return Err(CoreError::validation(
                format!("Select between {MIN_DECK_USERS} and {MAX_DECK_USERS} household users"),
                Some("seed_user_ids"),
            ));
        }

        let participants = self
            .validate_and_load_participants(actor.user_id, &selected_ids)
            .await?;
        let username_by_id: HashMap<UserId, String> = participants
            .iter()
            .map(|p| (p.user_id, p.username.clone()))
            .collect();

        // Never seed or disclose an opted-out host's watchlist or watch history to room joiners.
        let profile_seed_ids: Vec<UserId> = participants
            .iter()
            .filter(|p| p.share_watch_profile_in_household)
            .map(|p| p.user_id)
            .collect();

        let (watched_keys, candidates) = if profile_seed_ids.is_empty() {
            (HashSet::new(), HashMap::new())
        } else {
            (
                self.load_watched_tmdb_keys_for_users(&profile_seed_ids).await?,
                self.load_candidate_items_for_users(&profile_seed_ids).await?,
            )
        };

        let min_shared = profile_seed_ids.len().min(2);
        let seed_entries: Vec<((String, i32), CandidateMeta)> = if profile_seed_ids.is_empty() {
            Vec::new()
        } else {
            candidates
                .into_iter()
                .filter(|(key, _)| !watched_keys.contains(key))
                .filter(|((mt, _), _)| mt_filter.is_none_or(|f| mt == f))
                .filter(|(_, meta)| meta.user_ids.len() >= min_shared)
                .collect()
        };

        let local_map = self
            .load_local_catalog_by_tmdb_keys(
                &seed_entries.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            )
            .await?;

        let mut deck: Vec<MatchmakerOverlapItem> = Vec::with_capacity(target_len);
        let mut seen_keys: HashSet<(String, i32)> = HashSet::new();

        for ((mt, tid), meta) in seed_entries {
            let local = local_map.get(&(mt.clone(), tid));
            let item = build_overlap_item(mt.clone(), tid, &meta, local, &username_by_id);
            if !item_matches_filters(&item, available_only, max_runtime_mins, genre_filter.as_deref()) {
                continue;
            }
            if seen_keys.insert((mt, tid)) {
                deck.push(item);
            }
        }
        sort_overlap_items(&mut deck);
        deck.truncate(target_len);

        if deck.len() < target_len {
            let top_up = self
                .load_unwatched_server_deck_candidates(
                    &watched_keys,
                    &seen_keys,
                    mt_filter,
                    max_runtime_mins,
                    genre_filter.as_deref(),
                    target_len - deck.len(),
                )
                .await?;
            deck.extend(top_up);
        }

        Ok((participants, deck))
    }

    async fn validate_and_load_participants(
        &self,
        actor_id: UserId,
        selected_ids: &[UserId],
    ) -> Result<Vec<MatchmakerHouseholdUser>, CoreError> {
        let conn = self.db.read().conn();
        let id_strs: Vec<String> = selected_ids.iter().map(ToString::to_string).collect();
        let rows = users::Entity::find()
            .filter(users::Column::Id.is_in(id_strs))
            .all(conn)
            .await?;
        let by_id: HashMap<String, users::Model> =
            rows.into_iter().map(|u| (u.id.clone(), u)).collect();

        // Validate existence, active status, and opt-out privacy BEFORE querying watchlist counts.
        let mut validated = Vec::with_capacity(selected_ids.len());
        for &uid in selected_ids {
            let uid_str = uid.to_string();
            let Some(user) = by_id.get(&uid_str) else {
                return Err(CoreError::NotFound(format!("Household user {uid} not found")));
            };
            if user.disabled {
                return Err(CoreError::NotFound(format!("Household user {uid} is not active")));
            }
            let is_self = uid == actor_id;
            let shares = user_shares_watch_profile(&user.preferences_json);
            if !is_self && !shares {
                return Err(CoreError::Forbidden(
                    "One or more selected users have opted out of Household Matchmaker".to_string(),
                ));
            }
            validated.push((uid, user.username.clone(), is_self, shares));
        }
        let counts = self.count_user_matchmaker_items(selected_ids).await?;
        let participants = validated
            .into_iter()
            .map(|(uid, username, is_self, shares)| MatchmakerHouseholdUser {
                user_id: uid,
                username,
                is_self,
                share_watch_profile_in_household: shares,
                watchlist_count: counts.get(&uid).copied().unwrap_or(0),
            })
            .collect();
        Ok(participants)
    }

    async fn count_user_matchmaker_items(
        &self,
        user_ids: &[UserId],
    ) -> Result<HashMap<UserId, u64>, CoreError> {
        if user_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut keys_by_user: HashMap<UserId, HashSet<(String, i32)>> = HashMap::new();
        let id_strs: Vec<String> = user_ids.iter().map(ToString::to_string).collect();

        for chunk in id_strs.chunks(IN_CHUNK_SIZE) {
            let wl_rows = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in wl_rows {
                if r.tmdb_id <= 0 {
                    continue;
                }
                if let Ok(uid) = r.user_id.parse::<UserId>() {
                    keys_by_user
                        .entry(uid)
                        .or_default()
                        .insert((normalize_media_type(&r.media_type).to_string(), r.tmdb_id));
                }
            }

            let lists = import_lists::Entity::find()
                .filter(import_lists::Column::OwnerUserId.is_in(chunk.to_vec()))
                .filter(import_lists::Column::Enabled.eq(true))
                .all(conn)
                .await?;
            if !lists.is_empty() {
                let owner_by_list: HashMap<i64, UserId> = lists
                    .iter()
                    .filter_map(|l| {
                        let uid = l.owner_user_id.as_deref()?.parse::<UserId>().ok()?;
                        Some((l.id, uid))
                    })
                    .collect();
                let list_ids: Vec<i64> = owner_by_list.keys().copied().collect();
                for lchunk in list_ids.chunks(IN_CHUNK_SIZE) {
                    let items = import_list_items::Entity::find()
                        .filter(import_list_items::Column::ImportListId.is_in(lchunk.to_vec()))
                        .all(conn)
                        .await?;
                    for it in items {
                        if it.tmdb_id <= 0 {
                            continue;
                        }
                        if let Some(&uid) = owner_by_list.get(&it.import_list_id) {
                            keys_by_user
                                .entry(uid)
                                .or_default()
                                .insert((normalize_media_type(&it.media_type).to_string(), it.tmdb_id));
                        }
                    }
                }
            }
        }

        Ok(keys_by_user
            .into_iter()
            .map(|(uid, set)| (uid, set.len() as u64))
            .collect())
    }

    async fn load_watched_tmdb_keys_for_users(
        &self,
        user_ids: &[UserId],
    ) -> Result<HashSet<(String, i32)>, CoreError> {
        let conn = self.db.read().conn();
        let id_strs: Vec<String> = user_ids.iter().map(ToString::to_string).collect();
        let mut watched_media_ids: HashSet<i64> = HashSet::new();

        for chunk in id_strs.chunks(IN_CHUNK_SIZE) {
            let rows = media_watch_state::Entity::find()
                .filter(media_watch_state::Column::UserId.is_in(chunk.to_vec()))
                .filter(media_watch_state::Column::PlayCount.gt(0))
                .all(conn)
                .await?;
            for r in rows {
                watched_media_ids.insert(r.media_item_id);
            }
        }

        let mut keys = HashSet::new();
        let ids_vec: Vec<i64> = watched_media_ids.into_iter().collect();
        for chunk in ids_vec.chunks(IN_CHUNK_SIZE) {
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .all(conn)
                .await?;
            for r in ext_rows {
                let Ok(tid) = r.external_id.trim().parse::<i32>() else {
                    continue;
                };
                if tid <= 0 {
                    continue;
                }
                let mt = if r.provider == ExternalIdProvider::TmdbTv.as_str() {
                    "tv"
                } else {
                    "movie"
                };
                keys.insert((mt.to_string(), tid));
            }
        }
        Ok(keys)
    }

    async fn load_candidate_items_for_users(
        &self,
        user_ids: &[UserId],
    ) -> Result<HashMap<(String, i32), CandidateMeta>, CoreError> {
        let conn = self.db.read().conn();
        let id_strs: Vec<String> = user_ids.iter().map(ToString::to_string).collect();
        let mut candidates: HashMap<(String, i32), CandidateMeta> = HashMap::new();

        for chunk in id_strs.chunks(IN_CHUNK_SIZE) {
            let wl_rows = user_watchlist_items::Entity::find()
                .filter(user_watchlist_items::Column::UserId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in wl_rows {
                if r.tmdb_id <= 0 {
                    continue;
                }
                let Ok(uid) = r.user_id.parse::<UserId>() else {
                    continue;
                };
                let key = (normalize_media_type(&r.media_type).to_string(), r.tmdb_id);
                let entry = candidates.entry(key).or_default();
                if entry.title.is_empty() {
                    entry.title = r.title;
                }
                if entry.year.is_none() {
                    entry.year = r.year;
                }
                if entry.poster_url.is_none() {
                    entry.poster_url = r.poster_url;
                }
                entry.user_ids.insert(uid);
                entry.from_watchlist = true;
            }

            let lists = import_lists::Entity::find()
                .filter(import_lists::Column::OwnerUserId.is_in(chunk.to_vec()))
                .filter(import_lists::Column::Enabled.eq(true))
                .all(conn)
                .await?;
            if !lists.is_empty() {
                let owner_by_list: HashMap<i64, UserId> = lists
                    .iter()
                    .filter_map(|l| {
                        let uid = l.owner_user_id.as_deref()?.parse::<UserId>().ok()?;
                        Some((l.id, uid))
                    })
                    .collect();
                let list_ids: Vec<i64> = owner_by_list.keys().copied().collect();
                for lchunk in list_ids.chunks(IN_CHUNK_SIZE) {
                    let items = import_list_items::Entity::find()
                        .filter(import_list_items::Column::ImportListId.is_in(lchunk.to_vec()))
                        .all(conn)
                        .await?;
                    for it in items {
                        if it.tmdb_id <= 0 {
                            continue;
                        }
                        let Some(&uid) = owner_by_list.get(&it.import_list_id) else {
                            continue;
                        };
                        let key = (normalize_media_type(&it.media_type).to_string(), it.tmdb_id);
                        let entry = candidates.entry(key).or_default();
                        if entry.title.is_empty() {
                            entry.title = it.title;
                        }
                        if entry.year.is_none() {
                            entry.year = it.year;
                        }
                        if entry.overview.is_none() {
                            entry.overview = it.overview;
                        }
                        if entry.poster_url.is_none() {
                            entry.poster_url = it.poster_url;
                        }
                        if entry.tmdb_rating.is_none() {
                            entry.tmdb_rating = it.vote_average;
                        }
                        entry.user_ids.insert(uid);
                        entry.from_personal_list = true;
                    }
                }
            }
        }
        Ok(candidates)
    }

    async fn load_local_catalog_by_tmdb_keys(
        &self,
        keys: &[(String, i32)],
    ) -> Result<HashMap<(String, i32), LocalCatalogInfo>, CoreError> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.db.read().conn();
        let mut movie_ids = Vec::new();
        let mut tv_ids = Vec::new();
        for (mt, tid) in keys {
            if mt == "tv" {
                tv_ids.push(tid.to_string());
            } else {
                movie_ids.push(tid.to_string());
            }
        }

        let mut key_to_media: HashMap<(String, i32), i64> = HashMap::new();
        for chunk in movie_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbMovie.as_str()))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                if let Ok(tid) = r.external_id.trim().parse::<i32>() {
                    key_to_media.insert(("movie".to_string(), tid), r.media_item_id);
                }
            }
        }
        for chunk in tv_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbTv.as_str()))
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                if let Ok(tid) = r.external_id.trim().parse::<i32>() {
                    key_to_media.insert(("tv".to_string(), tid), r.media_item_id);
                }
            }
        }

        if key_to_media.is_empty() {
            return Ok(HashMap::new());
        }

        let media_ids: Vec<i64> = key_to_media
            .values()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let info_by_media_id = self.load_local_catalog_by_media_ids(&media_ids).await?;

        let mut out = HashMap::new();
        for (key, mid) in key_to_media {
            if let Some(info) = info_by_media_id.get(&mid) {
                out.insert(key, info_clone(info));
            }
        }
        Ok(out)
    }

    async fn load_local_catalog_by_media_ids(
        &self,
        media_ids: &[i64],
    ) -> Result<HashMap<i64, LocalCatalogInfo>, CoreError> {
        let conn = self.db.read().conn();
        let items = fetch_media_items_by_ids(conn, media_ids).await?;
        let mut available_set: HashSet<i64> = HashSet::new();
        let mut imdb_by_media: HashMap<i64, f64> = HashMap::new();
        let mut genre_ids_by_media: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut all_genre_ids: BTreeSet<i64> = BTreeSet::new();

        for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
            let targets = version_targets::Entity::find()
                .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(version_targets::Column::FileCount.gt(0))
                .all(conn)
                .await?;
            for t in targets {
                available_set.insert(t.media_item_id);
            }

            let ratings = media_ratings::Entity::find()
                .filter(media_ratings::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_ratings::Column::Source.eq("imdb"))
                .all(conn)
                .await?;
            for r in ratings {
                imdb_by_media.insert(r.media_item_id, r.score);
            }

            let links = media_item_genres::Entity::find()
                .filter(media_item_genres::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for l in links {
                genre_ids_by_media
                    .entry(l.media_item_id)
                    .or_default()
                    .push(l.genre_id);
                all_genre_ids.insert(l.genre_id);
            }
        }

        let mut genre_names: HashMap<i64, String> = HashMap::new();
        let gid_vec: Vec<i64> = all_genre_ids.into_iter().collect();
        for chunk in gid_vec.chunks(IN_CHUNK_SIZE) {
            let rows = genres::Entity::find()
                .filter(genres::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for g in rows {
                genre_names.insert(g.id, g.name);
            }
        }

        let mut out = HashMap::with_capacity(items.len());
        for (mid, m) in items {
            let mut gnames: Vec<String> = genre_ids_by_media
                .get(&mid)
                .into_iter()
                .flatten()
                .filter_map(|gid| genre_names.get(gid).cloned())
                .collect();
            gnames.sort();
            gnames.dedup();
            out.insert(
                mid,
                LocalCatalogInfo {
                    media_item_id: mid,
                    title: m.title,
                    year: m.year,
                    overview: m.overview,
                    poster_url: m.poster_url,
                    backdrop_url: m.backdrop_url,
                    runtime_mins: m.runtime_mins,
                    imdb_rating: m.imdb_rating.or_else(|| imdb_by_media.get(&mid).copied()),
                    tmdb_rating: m.tmdb_rating,
                    is_available_now: available_set.contains(&mid),
                    genres: gnames,
                },
            );
        }
        Ok(out)
    }

    async fn load_unwatched_server_deck_candidates(
        &self,
        watched_keys: &HashSet<(String, i32)>,
        seen_keys: &HashSet<(String, i32)>,
        mt_filter: Option<&str>,
        max_runtime_mins: Option<i32>,
        genre_filter: Option<&str>,
        needed: usize,
    ) -> Result<Vec<MatchmakerOverlapItem>, CoreError> {
        if needed == 0 {
            return Ok(Vec::new());
        }
        let conn = self.db.read().conn();
        let mut select = marquee_db::entities::media_items::Entity::find().filter(Expr::cust(
            "EXISTS (SELECT 1 FROM version_targets vt WHERE vt.media_item_id = \"media_items\".\"id\" AND vt.file_count > 0)",
        ));
        if let Some(mt) = mt_filter {
            if mt == "tv" {
                select = select.filter(
                    marquee_db::entities::media_items::Column::MediaType
                        .is_in(["series", "anime"]),
                );
            } else {
                select = select.filter(marquee_db::entities::media_items::Column::MediaType.eq("movie"));
            }
        }
        if let Some(max_rt) = max_runtime_mins {
            select = select.filter(
                Condition::any()
                    .add(marquee_db::entities::media_items::Column::RuntimeMins.lte(max_rt))
                    .add(marquee_db::entities::media_items::Column::RuntimeMins.is_null()),
            );
        }
        let candidate_rows = select
            .order_by_desc(marquee_db::entities::media_items::Column::ImdbRating)
            .order_by_desc(marquee_db::entities::media_items::Column::TmdbRating)
            .order_by_desc(marquee_db::entities::media_items::Column::Id)
            .limit(250)
            .all(conn)
            .await?;
        let avail_media_ids: Vec<i64> = candidate_rows.into_iter().map(|m| m.id).collect();
        if avail_media_ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut tmdb_by_media: HashMap<i64, (String, i32)> = HashMap::new();
        for chunk in avail_media_ids.chunks(IN_CHUNK_SIZE) {
            let ext_rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .all(conn)
                .await?;
            for r in ext_rows {
                let Ok(tid) = r.external_id.trim().parse::<i32>() else {
                    continue;
                };
                if tid <= 0 {
                    continue;
                }
                let mt = if r.provider == ExternalIdProvider::TmdbTv.as_str() {
                    "tv"
                } else {
                    "movie"
                };
                tmdb_by_media
                    .entry(r.media_item_id)
                    .or_insert_with(|| (mt.to_string(), tid));
            }
        }

        let local_by_mid = self.load_local_catalog_by_media_ids(&avail_media_ids).await?;
        let mut items = Vec::new();
        for (mid, info) in local_by_mid {
            let Some((mt, tid)) = tmdb_by_media.get(&mid) else {
                continue;
            };
            if mt_filter.is_some_and(|f| mt != f) {
                continue;
            }
            let key = (mt.clone(), *tid);
            if watched_keys.contains(&key) || seen_keys.contains(&key) {
                continue;
            }
            let item = MatchmakerOverlapItem {
                media_type: mt.clone(),
                tmdb_id: *tid,
                title: info.title,
                year: info.year,
                overview: info.overview,
                poster_url: info.poster_url,
                backdrop_url: info.backdrop_url,
                runtime_mins: info.runtime_mins,
                genres: info.genres,
                imdb_rating: info.imdb_rating,
                tmdb_rating: info.tmdb_rating,
                is_available_now: true,
                media_item_id: Some(MediaItemId::new(info.media_item_id)),
                shared_user_ids: Vec::new(),
                shared_usernames: Vec::new(),
                shared_user_count: 0,
                source: "server_catalog".to_string(),
            };
            if !item_matches_filters(&item, true, max_runtime_mins, genre_filter) {
                continue;
            }
            items.push(item);
        }

        sort_overlap_items(&mut items);
        items.truncate(needed);
        Ok(items)
    }
}

fn info_clone(info: &LocalCatalogInfo) -> LocalCatalogInfo {
    LocalCatalogInfo {
        media_item_id: info.media_item_id,
        title: info.title.clone(),
        year: info.year,
        overview: info.overview.clone(),
        poster_url: info.poster_url.clone(),
        backdrop_url: info.backdrop_url.clone(),
        runtime_mins: info.runtime_mins,
        imdb_rating: info.imdb_rating,
        tmdb_rating: info.tmdb_rating,
        is_available_now: info.is_available_now,
        genres: info.genres.clone(),
    }
}

fn build_overlap_item(
    media_type: String,
    tmdb_id: i32,
    meta: &CandidateMeta,
    local: Option<&LocalCatalogInfo>,
    username_by_id: &HashMap<UserId, String>,
) -> MatchmakerOverlapItem {
    let shared_user_ids: Vec<UserId> = meta.user_ids.iter().copied().collect();
    let shared_usernames: Vec<String> = shared_user_ids
        .iter()
        .filter_map(|uid| username_by_id.get(uid).cloned())
        .collect();
    let shared_user_count = shared_user_ids.len() as u32;
    let source = match (meta.from_watchlist, meta.from_personal_list) {
        (true, true) => "watchlist+list",
        (true, false) => "watchlist",
        (false, true) => "personal_list",
        (false, false) => "server_catalog",
    }
    .to_string();

    if let Some(loc) = local {
        MatchmakerOverlapItem {
            media_type,
            tmdb_id,
            title: if loc.title.is_empty() {
                meta.title.clone()
            } else {
                loc.title.clone()
            },
            year: loc.year.or(meta.year),
            overview: loc.overview.clone().or_else(|| meta.overview.clone()),
            poster_url: loc.poster_url.clone().or_else(|| meta.poster_url.clone()),
            backdrop_url: loc.backdrop_url.clone(),
            runtime_mins: loc.runtime_mins,
            genres: loc.genres.clone(),
            imdb_rating: loc.imdb_rating,
            tmdb_rating: loc.tmdb_rating.or(meta.tmdb_rating),
            is_available_now: loc.is_available_now,
            media_item_id: Some(MediaItemId::new(loc.media_item_id)),
            shared_user_ids,
            shared_usernames,
            shared_user_count,
            source,
        }
    } else {
        MatchmakerOverlapItem {
            media_type,
            tmdb_id,
            title: meta.title.clone(),
            year: meta.year,
            overview: meta.overview.clone(),
            poster_url: meta.poster_url.clone(),
            backdrop_url: None,
            runtime_mins: None,
            genres: Vec::new(),
            imdb_rating: None,
            tmdb_rating: meta.tmdb_rating,
            is_available_now: false,
            media_item_id: None,
            shared_user_ids,
            shared_usernames,
            shared_user_count,
            source,
        }
    }
}

fn item_matches_filters(
    item: &MatchmakerOverlapItem,
    available_only: bool,
    max_runtime_mins: Option<i32>,
    genre_filter: Option<&str>,
) -> bool {
    if available_only && !item.is_available_now {
        return false;
    }
    if let Some(max_rt) = max_runtime_mins
        && item.runtime_mins.is_some_and(|rt| rt > max_rt)
    {
        return false;
    }
    if let Some(gf) = genre_filter
        && !item.genres.iter().any(|g| g.eq_ignore_ascii_case(gf))
    {
        return false;
    }
    true
}

fn sort_overlap_items(items: &mut [MatchmakerOverlapItem]) {
    items.sort_by(|a, b| {
        b.shared_user_count
            .cmp(&a.shared_user_count)
            .then_with(|| b.is_available_now.cmp(&a.is_available_now))
            .then_with(|| {
                best_rating_sort_key(b.imdb_rating, b.tmdb_rating)
                    .cmp(&best_rating_sort_key(a.imdb_rating, a.tmdb_rating))
            })
            .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
    });
}
