//! Deterministic read-only Personal Taste shelves (`ReadDb` + cached TMDB recommendations).
//!
//! Owns [`ReadModelService::personal_taste_shelves_for_actor`] building up to 3 shelf kinds:
//! 1. *"Because You Watched {Title}"* (instance-owned Moka-cached TMDB `/recommendations`),
//! 2. *"More From {Director / Actor}"* (local catalog credits with `>= 2` completed watches), and
//! 3. *"Unwatched Server Gems For You"* (100% offline SQL over top 3 watched genres, IMDb `>= 7.3`).
//!
//! Does *not* mutate DB rows or invoke LLMs/external AI providers.
//! Invariants: strictly `ReadDb`-only; subtracts every `media_item_id` with `play_count > 0` for
//! the actor; gracefully skips upstream TMDB recommendations when TMDB is unconfigured or fails.

use std::collections::{BTreeMap, HashMap, HashSet};

use marquee_db::entities::{
    genres, media_external_ids, media_item_credits, media_item_genres, media_items,
    media_ratings, media_watch_state, people, user_watchlist_items, version_targets,
};
use marquee_domain::{ExternalIdProvider, MediaItemId, MediaType, PersonId};
use marquee_integrations::metadata::TmdbDiscoverEntry;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde::{Deserialize, Serialize};

use super::types::DiscoverEntryView;
use super::{IN_CHUNK_SIZE, ReadModelService, fetch_media_items_by_ids, tmdb_cache_key_prefix};
use crate::auth::AuthPrincipal;
use crate::error::CoreError;

const MAX_ITEMS_PER_SHELF: usize = 20;
const MAX_BYW_SHELVES: usize = 3;
const MAX_PERSON_SHELVES: usize = 2;
const MIN_SERVER_GEM_IMDB: f64 = 7.3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasteShelfKind {
    BecauseYouWatched,
    MoreFromPerson,
    UnwatchedServerGems,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalTasteShelfView {
    pub id: String,
    pub kind: TasteShelfKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub seed_media_item_id: Option<MediaItemId>,
    pub seed_person_id: Option<PersonId>,
    pub items: Vec<DiscoverEntryView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalTasteResponseView {
    pub has_watch_history: bool,
    pub shelves: Vec<PersonalTasteShelfView>,
}

fn discover_media_type_str(media_type: &str) -> &'static str {
    if media_type.eq_ignore_ascii_case("movie") {
        "movies"
    } else {
        "tv"
    }
}

fn to_domain_media_type(raw: &str) -> MediaType {
    match raw.to_ascii_lowercase().as_str() {
        "series" | "tv" => MediaType::Series,
        "anime" => MediaType::Anime,
        _ => MediaType::Movie,
    }
}

fn rating_sort_key(imdb: Option<f64>, tmdb: Option<f64>) -> i64 {
    let best = imdb.or(tmdb).unwrap_or(0.0);
    (best * 100.0).round() as i64
}

impl ReadModelService {
    /// Returns deterministic personalized Discover shelves for `actor`, subtracting every title
    /// `actor` has already completed (`play_count > 0` in `media_watch_state`).
    pub async fn personal_taste_shelves_for_actor(
        &self,
        actor: &AuthPrincipal,
    ) -> Result<PersonalTasteResponseView, CoreError> {
        let conn = self.db.read().conn();
        let uid_str = actor.user_id.to_string();

        let watch_rows = media_watch_state::Entity::find()
            .filter(media_watch_state::Column::UserId.eq(&uid_str))
            .filter(media_watch_state::Column::PlayCount.gt(0))
            .order_by_desc(media_watch_state::Column::LastWatchedAt)
            .order_by_desc(media_watch_state::Column::Id)
            .all(conn)
            .await?;

        if watch_rows.is_empty() {
            return Ok(PersonalTasteResponseView {
                has_watch_history: false,
                shelves: Vec::new(),
            });
        }

        let mut watched_media_ids: Vec<i64> = Vec::new();
        let mut watched_set: HashSet<i64> = HashSet::new();
        for row in &watch_rows {
            if watched_set.insert(row.media_item_id) {
                watched_media_ids.push(row.media_item_id);
            }
        }

        let watched_items = fetch_media_items_by_ids(conn, &watched_media_ids).await?;

        // Map watched local IDs -> TMDB IDs (and collect watched `(discover_mt, tmdb_id)` pairs).
        let mut watched_tmdb: HashSet<(String, i32)> = HashSet::new();
        let mut tmdb_by_media_id: HashMap<i64, (MediaType, i32)> = HashMap::new();
        for chunk in watched_media_ids.chunks(IN_CHUNK_SIZE) {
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
                let (mt, discover_mt) = if r.provider == ExternalIdProvider::TmdbTv.as_str() {
                    let dom = watched_items
                        .get(&r.media_item_id)
                        .map(|m| to_domain_media_type(&m.media_type))
                        .unwrap_or(MediaType::Series);
                    (dom, "tv")
                } else {
                    (MediaType::Movie, "movies")
                };
                watched_tmdb.insert((discover_mt.to_string(), tid));
                tmdb_by_media_id
                    .entry(r.media_item_id)
                    .or_insert((mt, tid));
            }
        }

        let mut shelves: Vec<PersonalTasteShelfView> = Vec::new();

        // 1. "Because You Watched {Title}" (cached TMDB recommendations, best-effort).
        shelves.extend(
            self.build_because_you_watched_shelves(
                actor,
                &watched_media_ids,
                &watched_items,
                &tmdb_by_media_id,
                &watched_tmdb,
            )
            .await,
        );

        // 2. "More From {Director / Actor}" (local catalog credits, >= 2 completed watches).
        shelves.extend(
            self.build_more_from_person_shelves(actor, &watched_media_ids, &watched_set)
                .await?,
        );

        // 3. "Unwatched Server Gems For You" (offline ReadDb SQL over top 3 watched genres).
        if let Some(gems_shelf) = self
            .build_unwatched_server_gems_shelf(actor, &watched_media_ids, &watched_set)
            .await?
        {
            shelves.push(gems_shelf);
        }

        Ok(PersonalTasteResponseView {
            has_watch_history: true,
            shelves,
        })
    }

    async fn build_because_you_watched_shelves(
        &self,
        actor: &AuthPrincipal,
        watched_media_ids: &[i64],
        watched_items: &HashMap<i64, media_items::Model>,
        tmdb_by_media_id: &HashMap<i64, (MediaType, i32)>,
        watched_tmdb: &HashSet<(String, i32)>,
    ) -> Vec<PersonalTasteShelfView> {
        let Ok(meta) = self.settings.get_metadata().await else {
            return Vec::new();
        };
        let Ok(client) = self.settings.tmdb_client().await else {
            return Vec::new();
        };
        let prefix = tmdb_cache_key_prefix(&meta.tmdb_mode, Some(&meta.settings.tmdb_base_url));

        // Prioritize recently completed high-rated titles (>= 7.0), falling back to recency.
        let mut high_rated_seeds = Vec::new();
        let mut fallback_seeds = Vec::new();
        for &mid in watched_media_ids {
            let Some(item) = watched_items.get(&mid) else {
                continue;
            };
            let Some(&(mt, tmdb_id)) = tmdb_by_media_id.get(&mid) else {
                continue;
            };
            let best_rating = item.imdb_rating.or(item.tmdb_rating).unwrap_or(0.0);
            if best_rating >= 7.0 {
                high_rated_seeds.push((mid, item, mt, tmdb_id));
            } else {
                fallback_seeds.push((mid, item, mt, tmdb_id));
            }
        }
        high_rated_seeds.extend(fallback_seeds);

        let mut out = Vec::new();
        for (mid, item, mt, seed_tmdb_id) in high_rated_seeds {
            if out.len() >= MAX_BYW_SHELVES {
                break;
            }
            let kind = if mt == MediaType::Movie { "movie" } else { "tv" };
            let cache_key = format!(
                "tmdb:rec:{prefix}:{kind}:{seed_tmdb_id}:{}",
                meta.settings.language
            );
            let recs = if let Some(cached) = self.recommendations_cache.get(&cache_key).await {
                cached
            } else {
                match client.fetch_recommendations(mt, seed_tmdb_id).await {
                    Ok(fetched) => {
                        self.recommendations_cache
                            .insert(cache_key, fetched.clone())
                            .await;
                        fetched
                    }
                    Err(err) => {
                        tracing::debug!(
                            media_item_id = mid,
                            tmdb_id = seed_tmdb_id,
                            error = %marquee_integrations::http::redact_urls_in_text(&err.to_string()),
                            "Skipping Taste recommendations seed after upstream error"
                        );
                        continue;
                    }
                }
            };

            let seed_key = (discover_media_type_str(&item.media_type).to_string(), seed_tmdb_id);
            let mut seen = HashSet::new();
            let filtered: Vec<TmdbDiscoverEntry> = recs
                .into_iter()
                .filter(|e| {
                    let key = (e.media_type.clone(), e.tmdb_id);
                    e.tmdb_id > 0
                        && key != seed_key
                        && !watched_tmdb.contains(&key)
                        && seen.insert(key)
                })
                .take(MAX_ITEMS_PER_SHELF)
                .collect();

            if filtered.is_empty() {
                continue;
            }
            let Ok(enriched) = self
                .enrich_discover_entries_for_user(Some(actor.user_id), filtered, false)
                .await
            else {
                continue;
            };
            if enriched.is_empty() {
                continue;
            }
            out.push(PersonalTasteShelfView {
                id: format!("taste:byw:{mid}"),
                kind: TasteShelfKind::BecauseYouWatched,
                title: format!("Because You Watched {}", item.title),
                subtitle: item.year.map(|y| y.to_string()),
                seed_media_item_id: Some(MediaItemId::new(mid)),
                seed_person_id: None,
                items: enriched,
            });
        }
        out
    }

    async fn build_more_from_person_shelves(
        &self,
        actor: &AuthPrincipal,
        watched_media_ids: &[i64],
        watched_set: &HashSet<i64>,
    ) -> Result<Vec<PersonalTasteShelfView>, CoreError> {
        let conn = self.db.read().conn();
        let mut person_watches: HashMap<i64, HashSet<i64>> = HashMap::new();
        let mut person_is_director: HashSet<i64> = HashSet::new();

        for chunk in watched_media_ids.chunks(IN_CHUNK_SIZE) {
            let credits = media_item_credits::Entity::find()
                .filter(media_item_credits::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for c in credits {
                let is_dir = c.credit_type.eq_ignore_ascii_case("crew")
                    && c.job
                        .as_deref()
                        .is_some_and(|j| j.eq_ignore_ascii_case("director"));
                let is_lead_cast =
                    c.credit_type.eq_ignore_ascii_case("cast") && c.billing_order < 6;
                if is_dir || is_lead_cast {
                    person_watches
                        .entry(c.person_id)
                        .or_default()
                        .insert(c.media_item_id);
                    if is_dir {
                        person_is_director.insert(c.person_id);
                    }
                }
            }
        }

        let mut ranked_people: Vec<(i64, usize, bool)> = person_watches
            .into_iter()
            .filter_map(|(pid, mids)| {
                let cnt = mids.len();
                (cnt >= 2).then_some((pid, cnt, person_is_director.contains(&pid)))
            })
            .collect();
        ranked_people.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
        });

        let mut out = Vec::new();
        for (pid, watched_count, is_dir) in ranked_people.into_iter().take(6) {
            if out.len() >= MAX_PERSON_SHELVES {
                break;
            }
            let Some(person) = people::Entity::find_by_id(pid).one(conn).await? else {
                continue;
            };
            let candidate_ids: Vec<i64> = media_item_credits::Entity::find()
                .filter(media_item_credits::Column::PersonId.eq(pid))
                .all(conn)
                .await?
                .into_iter()
                .filter(|c| !watched_set.contains(&c.media_item_id))
                .map(|c| c.media_item_id)
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            if candidate_ids.is_empty() {
                continue;
            }

            let items_map = fetch_media_items_by_ids(conn, &candidate_ids).await?;
            let avail_set = load_available_media_ids(conn, &candidate_ids).await?;
            let tmdb_map = load_tmdb_ids_by_media_id(conn, &candidate_ids).await?;

            let mut entries_with_rank: Vec<(bool, i64, i64, TmdbDiscoverEntry)> = Vec::new();
            for mid in candidate_ids {
                let Some(item) = items_map.get(&mid) else {
                    continue;
                };
                let Some(&tmdb_id) = tmdb_map.get(&mid) else {
                    continue;
                };
                let avail = avail_set.contains(&mid);
                entries_with_rank.push((
                    avail,
                    rating_sort_key(item.imdb_rating, item.tmdb_rating),
                    mid,
                    TmdbDiscoverEntry {
                        tmdb_id,
                        media_type: discover_media_type_str(&item.media_type).to_string(),
                        title: item.title.clone(),
                        year: item.year,
                        release_date: None,
                        overview: item.overview.clone(),
                        poster_url: item.poster_url.clone(),
                        backdrop_url: item.backdrop_url.clone(),
                        vote_average: item.imdb_rating.or(item.tmdb_rating),
                        popularity: 0.0,
                    },
                ));
            }
            entries_with_rank.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| a.2.cmp(&b.2))
            });
            let entries: Vec<TmdbDiscoverEntry> = entries_with_rank
                .into_iter()
                .take(MAX_ITEMS_PER_SHELF)
                .map(|(_, _, _, e)| e)
                .collect();
            if entries.is_empty() {
                continue;
            }
            let enriched = self
                .enrich_discover_entries_for_user(Some(actor.user_id), entries, false)
                .await?;
            if enriched.is_empty() {
                continue;
            }
            let role_label = if is_dir { "Director" } else { "Actor" };
            out.push(PersonalTasteShelfView {
                id: format!("taste:person:{pid}"),
                kind: TasteShelfKind::MoreFromPerson,
                title: format!("More From {}", person.name),
                subtitle: Some(format!("{role_label} · {watched_count} watched")),
                seed_media_item_id: None,
                seed_person_id: Some(PersonId::new(pid)),
                items: enriched,
            });
        }
        Ok(out)
    }

    async fn build_unwatched_server_gems_shelf(
        &self,
        actor: &AuthPrincipal,
        watched_media_ids: &[i64],
        watched_set: &HashSet<i64>,
    ) -> Result<Option<PersonalTasteShelfView>, CoreError> {
        let conn = self.db.read().conn();

        let mut genre_counts: HashMap<i64, usize> = HashMap::new();
        for chunk in watched_media_ids.chunks(IN_CHUNK_SIZE) {
            let links = media_item_genres::Entity::find()
                .filter(media_item_genres::Column::MediaItemId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for l in links {
                *genre_counts.entry(l.genre_id).or_insert(0) += 1;
            }
        }
        if genre_counts.is_empty() {
            return Ok(None);
        }

        let mut top_genres: Vec<(i64, usize)> = genre_counts.into_iter().collect();
        top_genres.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top_genre_ids: Vec<i64> = top_genres.into_iter().take(3).map(|(gid, _)| gid).collect();

        let genre_names: BTreeMap<i64, String> = genres::Entity::find()
            .filter(genres::Column::Id.is_in(top_genre_ids.clone()))
            .all(conn)
            .await?
            .into_iter()
            .map(|g| (g.id, g.name))
            .collect();

        let mut candidate_genre_hits: HashMap<i64, usize> = HashMap::new();
        let matching_links = media_item_genres::Entity::find()
            .filter(media_item_genres::Column::GenreId.is_in(top_genre_ids.clone()))
            .all(conn)
            .await?;
        for l in matching_links {
            if !watched_set.contains(&l.media_item_id) {
                *candidate_genre_hits.entry(l.media_item_id).or_insert(0) += 1;
            }
        }
        if candidate_genre_hits.is_empty() {
            return Ok(None);
        }

        let candidate_ids: Vec<i64> = candidate_genre_hits.keys().copied().collect();
        let avail_set = load_available_media_ids(conn, &candidate_ids).await?;
        let avail_ids: Vec<i64> = candidate_ids
            .into_iter()
            .filter(|id| avail_set.contains(id))
            .collect();
        if avail_ids.is_empty() {
            return Ok(None);
        }

        let items_map = fetch_media_items_by_ids(conn, &avail_ids).await?;
        let tmdb_map = load_tmdb_ids_by_media_id(conn, &avail_ids).await?;

        // Pull fallback IMDb scores from media_ratings when media_items.imdb_rating is NULL.
        let mut imdb_ratings_override: HashMap<i64, f64> = HashMap::new();
        for chunk in avail_ids.chunks(IN_CHUNK_SIZE) {
            let ratings = media_ratings::Entity::find()
                .filter(media_ratings::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_ratings::Column::Source.eq("imdb"))
                .all(conn)
                .await?;
            for r in ratings {
                imdb_ratings_override.insert(r.media_item_id, r.score);
            }
        }

        // Exclude items already on the caller's watchlist.
        let wl_rows = user_watchlist_items::Entity::find()
            .filter(user_watchlist_items::Column::UserId.eq(actor.user_id.to_string()))
            .all(conn)
            .await?;
        let wl_tmdb: HashSet<(String, i32)> = wl_rows
            .into_iter()
            .map(|r| (discover_media_type_str(&r.media_type).to_string(), r.tmdb_id))
            .collect();

        let mut ranked: Vec<(usize, i64, i64, i64, TmdbDiscoverEntry)> = Vec::new();
        for mid in avail_ids {
            let Some(item) = items_map.get(&mid) else {
                continue;
            };
            let effective_imdb = item
                .imdb_rating
                .or_else(|| imdb_ratings_override.get(&mid).copied());
            let Some(imdb) = effective_imdb.filter(|&s| s >= MIN_SERVER_GEM_IMDB) else {
                continue;
            };
            let Some(&tmdb_id) = tmdb_map.get(&mid) else {
                continue;
            };
            let discover_mt = discover_media_type_str(&item.media_type).to_string();
            if wl_tmdb.contains(&(discover_mt.clone(), tmdb_id)) {
                continue;
            }
            let genre_hits = candidate_genre_hits.get(&mid).copied().unwrap_or(0);
            ranked.push((
                genre_hits,
                (imdb * 100.0).round() as i64,
                (item.tmdb_rating.unwrap_or(0.0) * 100.0).round() as i64,
                mid,
                TmdbDiscoverEntry {
                    tmdb_id,
                    media_type: discover_mt,
                    title: item.title.clone(),
                    year: item.year,
                    release_date: None,
                    overview: item.overview.clone(),
                    poster_url: item.poster_url.clone(),
                    backdrop_url: item.backdrop_url.clone(),
                    vote_average: Some(imdb),
                    popularity: 0.0,
                },
            ));
        }

        if ranked.is_empty() {
            return Ok(None);
        }
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.3.cmp(&b.3))
        });

        let entries: Vec<TmdbDiscoverEntry> = ranked
            .into_iter()
            .take(MAX_ITEMS_PER_SHELF)
            .map(|(_, _, _, _, e)| e)
            .collect();
        let enriched = self
            .enrich_discover_entries_for_user(Some(actor.user_id), entries, false)
            .await?;
        if enriched.is_empty() {
            return Ok(None);
        }

        let subtitle_labels: Vec<String> = top_genre_ids
            .iter()
            .filter_map(|gid| genre_names.get(gid).cloned())
            .collect();
        let subtitle = (!subtitle_labels.is_empty()).then(|| subtitle_labels.join(" · "));

        Ok(Some(PersonalTasteShelfView {
            id: "taste:server-gems".to_string(),
            kind: TasteShelfKind::UnwatchedServerGems,
            title: "Unwatched Server Gems For You".to_string(),
            subtitle,
            seed_media_item_id: None,
            seed_person_id: None,
            items: enriched,
        }))
    }
}

async fn load_available_media_ids(
    conn: &sea_orm::DatabaseConnection,
    media_ids: &[i64],
) -> Result<HashSet<i64>, CoreError> {
    let mut avail = HashSet::new();
    for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for vt in targets {
            if vt.file_count > 0 || vt.available_episode_count > 0 {
                avail.insert(vt.media_item_id);
            }
        }
    }
    Ok(avail)
}

async fn load_tmdb_ids_by_media_id(
    conn: &sea_orm::DatabaseConnection,
    media_ids: &[i64],
) -> Result<HashMap<i64, i32>, CoreError> {
    let mut out = HashMap::new();
    for chunk in media_ids.chunks(IN_CHUNK_SIZE) {
        let rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
            .filter(media_external_ids::Column::Provider.is_in([
                ExternalIdProvider::TmdbMovie.as_str(),
                ExternalIdProvider::TmdbTv.as_str(),
            ]))
            .all(conn)
            .await?;
        for r in rows {
            if let Ok(tid) = r.external_id.trim().parse::<i32>()
                && tid > 0
            {
                out.entry(r.media_item_id).or_insert(tid);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "taste_tests.rs"]
mod tests;
