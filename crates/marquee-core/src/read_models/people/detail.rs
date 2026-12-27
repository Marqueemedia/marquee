//! Read-only person detail and combined filmography hydration (`get_person_detail*`).
//!
//! Owns TMDB-backed and offline local-only person filmography projections cross-referenced against
//! local `media_external_ids` and `version_targets`. Does *not* own search (`people::search`).
//! Invariants: hides internal library metadata when `can_view_library` is `false`; cache keys
//! include `tmdb_cache_key_prefix`; uses `Reverse(t.id)` instead of negating `i64`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{
    media_external_ids, media_item_credits, media_items, people, version_targets,
};
use marquee_domain::{ExternalIdProvider, LibraryId, MediaItemId, MediaType, PersonId};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::TmdbPersonDetails;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::error::CoreError;
use crate::read_models::types::{PersonCreditItemView, PersonDetailView};
use crate::read_models::{IN_CHUNK_SIZE, ReadModelService, tmdb_cache_key_prefix};

impl ReadModelService {
    /// Loads a person's full profile and combined filmography with full library metadata.
    pub async fn get_person_detail(&self, tmdb_id: i32) -> Result<PersonDetailView, CoreError> {
        self.get_person_detail_for_actor(tmdb_id, true).await
    }

    /// Loads a person's full profile and combined filmography, stripping internal library metadata
    /// (`library_id`, `media_item_id`, quality/HDR/cutoff/monitored) when `can_view_library` is
    /// `false` (keeping `in_library` / `has_file` for Discover request badges).
    pub async fn get_person_detail_for_actor(
        &self,
        tmdb_id: i32,
        can_view_library: bool,
    ) -> Result<PersonDetailView, CoreError> {
        if tmdb_id <= 0 {
            return Err(CoreError::validation(
                "tmdb_id must be a positive integer",
                Some("tmdb_id"),
            ));
        }
        let conn = self.db.read().conn();

        let local_person = people::Entity::find()
            .filter(people::Column::TmdbId.eq(tmdb_id))
            .one(conn)
            .await?;

        let meta = self.settings.get_metadata().await?;
        let tmdb_detail: Option<TmdbPersonDetails> =
            if let Ok(client) = self.settings.tmdb_client().await {
                let prefix =
                    tmdb_cache_key_prefix(&meta.tmdb_mode, Some(&meta.settings.tmdb_base_url));
                let cache_key =
                    format!("tmdb:person:detail:{prefix}:{tmdb_id}:{}", meta.settings.language);
                if let Some(cached) = self.person_detail_cache.get(&cache_key).await {
                    Some(cached)
                } else {
                    match client.person_details(tmdb_id).await {
                        Ok(Some(detail)) => {
                            self.person_detail_cache
                                .insert(cache_key, detail.clone())
                                .await;
                            Some(detail)
                        }
                        Ok(None) => None,
                        Err(err) => {
                            tracing::warn!(
                                tmdb_id,
                                error = %redact_urls_in_text(&err.to_string()),
                                "TMDB person_details lookup failed"
                            );
                            None
                        }
                    }
                }
            } else {
                None
            };

        let mut view = if let Some(detail) = tmdb_detail {
            self.hydrate_tmdb_person_detail(conn, detail, local_person)
                .await?
        } else {
            let Some(person) = local_person else {
                return Err(CoreError::NotFound(format!("Person {tmdb_id} not found")));
            };
            self.hydrate_local_only_person_detail(conn, person).await?
        };

        if !can_view_library {
            for credit in &mut view.credits {
                credit.media_item_id = None;
                credit.library_id = None;
                credit.best_resolution = None;
                credit.best_hdr = None;
                credit.cutoff_met = None;
                credit.monitored = None;
            }
        }
        Ok(view)
    }

    async fn hydrate_tmdb_person_detail(
        &self,
        conn: &sea_orm::DatabaseConnection,
        detail: TmdbPersonDetails,
        local_person: Option<people::Model>,
    ) -> Result<PersonDetailView, CoreError> {
        let mut movie_ids: Vec<String> = Vec::new();
        let mut tv_ids: Vec<String> = Vec::new();
        for c in &detail.credits {
            if c.media_type == "movie" {
                movie_ids.push(c.tmdb_id.to_string());
            } else {
                tv_ids.push(c.tmdb_id.to_string());
            }
        }
        movie_ids.sort();
        movie_ids.dedup();
        tv_ids.sort();
        tv_ids.dedup();

        let mut local_by_key: HashMap<(String, i32), i64> = HashMap::new();
        for chunk in movie_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider
                        .eq(ExternalIdProvider::TmdbMovie.as_str()),
                )
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                if let Ok(tid) = r.external_id.parse::<i32>() {
                    local_by_key.insert(("movie".to_string(), tid), r.media_item_id);
                }
            }
        }
        for chunk in tv_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(
                    media_external_ids::Column::Provider.eq(ExternalIdProvider::TmdbTv.as_str()),
                )
                .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for r in rows {
                if let Ok(tid) = r.external_id.parse::<i32>() {
                    local_by_key.insert(("series".to_string(), tid), r.media_item_id);
                }
            }
        }

        let matched_item_ids: Vec<i64> = local_by_key
            .values()
            .copied()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let (item_media_types, best_targets) =
            load_local_target_snapshots(conn, &matched_item_ids).await?;

        let mut credits: Vec<PersonCreditItemView> = detail
            .credits
            .into_iter()
            .map(|c| {
                let local_id = local_by_key.get(&(c.media_type.clone(), c.tmdb_id)).copied();
                let target_snap = local_id.and_then(|mid| best_targets.get(&mid));
                let media_type = local_id
                    .and_then(|mid| item_media_types.get(&mid).copied())
                    .unwrap_or_else(|| {
                        if c.media_type == "movie" {
                            MediaType::Movie
                        } else {
                            MediaType::Series
                        }
                    });
                PersonCreditItemView {
                    tmdb_id: c.tmdb_id,
                    media_type,
                    title: c.title,
                    year: c.year,
                    release_date: c.release_date,
                    overview: c.overview,
                    poster_url: c.poster_url,
                    credit_type: c.credit_type,
                    character_name: c.character_name,
                    department: c.department,
                    job: c.job,
                    vote_average: c.vote_average,
                    popularity: c.popularity,
                    in_library: local_id.is_some(),
                    media_item_id: local_id.map(MediaItemId::new),
                    library_id: target_snap.map(|t| LibraryId::new(t.library_id)),
                    best_resolution: target_snap.and_then(|t| t.best_resolution.clone()),
                    best_hdr: target_snap.and_then(|t| t.best_hdr.clone()),
                    cutoff_met: target_snap.map(|t| t.cutoff_met),
                    monitored: target_snap.map(|t| t.monitored),
                    has_file: target_snap.map(|t| t.file_count > 0),
                }
            })
            .collect();

        sort_person_credits(&mut credits);

        let unique_in_library: HashSet<i64> = credits
            .iter()
            .filter_map(|c| c.media_item_id.map(MediaItemId::as_i64))
            .collect();
        let total_credits_count = credits
            .iter()
            .map(|c| (c.media_type, c.tmdb_id))
            .collect::<HashSet<_>>()
            .len();

        Ok(PersonDetailView {
            tmdb_id: detail.tmdb_id,
            person_id: local_person.map(|p| PersonId::new(p.id)),
            imdb_id: detail.imdb_id,
            name: detail.name,
            biography: detail.biography,
            birthday: detail.birthday,
            deathday: detail.deathday,
            place_of_birth: detail.place_of_birth,
            known_for_department: detail.known_for_department,
            profile_url: detail.profile_url,
            in_library_count: unique_in_library.len(),
            total_credits_count,
            credits,
        })
    }

    async fn hydrate_local_only_person_detail(
        &self,
        conn: &sea_orm::DatabaseConnection,
        person: people::Model,
    ) -> Result<PersonDetailView, CoreError> {
        let credit_rows = media_item_credits::Entity::find()
            .filter(media_item_credits::Column::PersonId.eq(person.id))
            .order_by_asc(media_item_credits::Column::BillingOrder)
            .all(conn)
            .await?;

        let item_ids: Vec<i64> = credit_rows
            .iter()
            .map(|c| c.media_item_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();

        let mut items_by_id: HashMap<i64, media_items::Model> = HashMap::new();
        for chunk in item_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_items::Entity::find()
                .filter(media_items::Column::Id.is_in(chunk.to_vec()))
                .all(conn)
                .await?;
            for m in rows {
                items_by_id.insert(m.id, m);
            }
        }

        let mut tmdb_by_item: HashMap<i64, i32> = HashMap::new();
        for chunk in item_ids.chunks(IN_CHUNK_SIZE) {
            let rows = media_external_ids::Entity::find()
                .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
                .filter(media_external_ids::Column::Provider.is_in([
                    ExternalIdProvider::TmdbMovie.as_str(),
                    ExternalIdProvider::TmdbTv.as_str(),
                ]))
                .all(conn)
                .await?;
            for r in rows {
                if let Ok(tid) = r.external_id.parse::<i32>() {
                    tmdb_by_item.insert(r.media_item_id, tid);
                }
            }
        }

        let (_, best_targets) = load_local_target_snapshots(conn, &item_ids).await?;

        let mut credits: Vec<PersonCreditItemView> = credit_rows
            .into_iter()
            .filter_map(|c| {
                let item = items_by_id.get(&c.media_item_id)?;
                let mt = MediaType::from_str(&item.media_type).unwrap_or(MediaType::Movie);
                let target_snap = best_targets.get(&item.id);
                Some(PersonCreditItemView {
                    tmdb_id: tmdb_by_item.get(&item.id).copied().unwrap_or(0),
                    media_type: mt,
                    title: item.title.clone(),
                    year: item.year,
                    release_date: item.year.map(|y| format!("{y}-01-01")),
                    overview: item.overview.clone(),
                    poster_url: item.poster_url.clone(),
                    credit_type: c.credit_type,
                    character_name: c.character_name,
                    department: c.department,
                    job: c.job,
                    vote_average: None,
                    popularity: 0.0,
                    in_library: true,
                    media_item_id: Some(MediaItemId::new(item.id)),
                    library_id: target_snap.map(|t| LibraryId::new(t.library_id)),
                    best_resolution: target_snap.and_then(|t| t.best_resolution.clone()),
                    best_hdr: target_snap.and_then(|t| t.best_hdr.clone()),
                    cutoff_met: target_snap.map(|t| t.cutoff_met),
                    monitored: target_snap.map(|t| t.monitored),
                    has_file: target_snap.map(|t| t.file_count > 0),
                })
            })
            .collect();

        sort_person_credits(&mut credits);
        let in_library_count = item_ids.len();

        Ok(PersonDetailView {
            tmdb_id: person.tmdb_id,
            person_id: Some(PersonId::new(person.id)),
            imdb_id: None,
            name: person.name,
            biography: None,
            birthday: None,
            deathday: None,
            place_of_birth: None,
            known_for_department: person.known_for_department,
            profile_url: person.profile_url,
            in_library_count,
            total_credits_count: in_library_count,
            credits,
        })
    }
}

async fn load_local_target_snapshots(
    conn: &sea_orm::DatabaseConnection,
    item_ids: &[i64],
) -> Result<(HashMap<i64, MediaType>, HashMap<i64, version_targets::Model>), CoreError> {
    let mut item_media_types: HashMap<i64, MediaType> = HashMap::new();
    let mut best_targets: HashMap<i64, version_targets::Model> = HashMap::new();
    if item_ids.is_empty() {
        return Ok((item_media_types, best_targets));
    }

    for chunk in item_ids.chunks(IN_CHUNK_SIZE) {
        let items = media_items::Entity::find()
            .filter(media_items::Column::Id.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for m in items {
            item_media_types.insert(
                m.id,
                MediaType::from_str(&m.media_type).unwrap_or(MediaType::Movie),
            );
        }

        let targets = version_targets::Entity::find()
            .filter(version_targets::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for t in targets {
            best_targets
                .entry(t.media_item_id)
                .and_modify(|cur| {
                    if target_priority(&t) > target_priority(cur) {
                        *cur = t.clone();
                    }
                })
                .or_insert(t);
        }
    }

    Ok((item_media_types, best_targets))
}

fn target_priority(t: &version_targets::Model) -> (bool, bool, bool, Reverse<i64>) {
    (t.cutoff_met, t.file_count > 0, t.monitored, Reverse(t.id))
}

fn sort_person_credits(credits: &mut [PersonCreditItemView]) {
    credits.sort_by(|a, b| {
        b.year
            .unwrap_or(-1)
            .cmp(&a.year.unwrap_or(-1))
            .then_with(|| {
                b.popularity
                    .partial_cmp(&a.popularity)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.title.cmp(&b.title))
    });
}
