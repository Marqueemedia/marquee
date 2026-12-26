//! Strictly read-only (`ReadDb`) people search, local library cast/crew listings, and person detail views.
//!
//! Owns `ReadModelService::search_people`, person credit/filmography hydration, and local-plus-TMDB
//! cross-referencing. Does *not* own syncing `people` / `media_item_credits` rows (`catalog`).
//! Invariants: zero DB writes; remote TMDB person lookups are cached in instance-owned Moka caches
//! and redact URLs in warning logs.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use marquee_db::entities::{
    media_external_ids, media_item_credits, media_items, people, version_targets,
};
use marquee_domain::{ExternalIdProvider, LibraryId, MediaItemId, MediaType, PersonId};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::{TmdbPersonDetails, TmdbPersonSearchResult};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, LikeExpr, Order, Query};
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, QuerySelect,
};

use super::browse::escape_like_contains;
use super::types::{
    LocalPersonSummaryView, PersonCreditItemView, PersonDetailView, PersonSearchResultView,
};
use super::{IN_CHUNK_SIZE, ReadModelService};
use crate::error::CoreError;

const LOCAL_PERSON_SEARCH_LIMIT: u64 = 20;
const MAX_LIBRARY_PEOPLE_LIMIT: u64 = 100;

#[derive(Debug, FromQueryResult)]
struct LocalPersonCountRow {
    id: i64,
    tmdb_id: i32,
    name: String,
    profile_url: Option<String>,
    known_for_department: Option<String>,
    media_count: i64,
}

impl ReadModelService {
    /// Search people across local catalog credits and (when TMDB is configured) TMDB `/search/person`.
    /// Strictly read-only on the DB; TMDB lookups are cached in the bounded instance-owned cache.
    pub async fn search_people(
        &self,
        term: &str,
        limit: u64,
    ) -> Result<Vec<PersonSearchResultView>, CoreError> {
        let clean = term.trim();
        if clean.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.clamp(1, 50) as usize;
        let conn = self.db.read().conn();

        // 1. Local people matching by normalized_name
        let pattern = escape_like_contains(&clean.to_lowercase());
        let local_people = people::Entity::find()
            .filter(
                Expr::col(people::Column::NormalizedName)
                    .like(LikeExpr::new(&pattern).escape('\\')),
            )
            .order_by_asc(people::Column::Name)
            .limit(LOCAL_PERSON_SEARCH_LIMIT)
            .all(conn)
            .await?;

        let mut merged_by_tmdb: HashMap<i32, PersonSearchResultView> = HashMap::new();
        let mut local_person_ids: Vec<i64> = Vec::new();
        let mut tmdb_by_person_id: HashMap<i64, i32> = HashMap::new();

        for p in local_people {
            local_person_ids.push(p.id);
            tmdb_by_person_id.insert(p.id, p.tmdb_id);
            merged_by_tmdb.insert(
                p.tmdb_id,
                PersonSearchResultView {
                    tmdb_id: p.tmdb_id,
                    person_id: Some(PersonId::new(p.id)),
                    name: p.name,
                    profile_url: p.profile_url,
                    known_for_department: p.known_for_department,
                    known_for_titles: Vec::new(),
                    library_count: 0,
                    popularity: 0.0,
                },
            );
        }

        // 2. Enrich from TMDB /search/person (cached) if configured
        let meta = self.settings.get_metadata().await?;
        let tmdb_hits: Vec<TmdbPersonSearchResult> = if let Ok(client) =
            self.settings.tmdb_client().await
        {
            let cache_key = format!(
                "tmdb:person:search:{}:{}:{}",
                clean.to_lowercase(),
                meta.settings.language,
                meta.settings.include_adult
            );
            if let Some(cached) = self.person_search_cache.get(&cache_key).await {
                cached
            } else {
                match client.search_person(clean).await {
                    Ok(hits) => {
                        self.person_search_cache
                            .insert(cache_key, hits.clone())
                            .await;
                        hits
                    }
                    Err(err) => {
                        tracing::warn!(
                            term = clean,
                            error = %redact_urls_in_text(&err.to_string()),
                            "TMDB search_person lookup failed"
                        );
                        Vec::new()
                    }
                }
            }
        } else {
            Vec::new()
        };

        let mut remote_only_tmdb_ids: Vec<i32> = Vec::new();
        for hit in tmdb_hits {
            if let Some(existing) = merged_by_tmdb.get_mut(&hit.tmdb_id) {
                if existing.profile_url.is_none() {
                    existing.profile_url = hit.profile_url;
                }
                if existing.known_for_department.is_none() {
                    existing.known_for_department = hit.known_for_department;
                }
                existing.known_for_titles = hit.known_for_titles;
                existing.popularity = hit.popularity;
            } else {
                remote_only_tmdb_ids.push(hit.tmdb_id);
                merged_by_tmdb.insert(
                    hit.tmdb_id,
                    PersonSearchResultView {
                        tmdb_id: hit.tmdb_id,
                        person_id: None,
                        name: hit.name,
                        profile_url: hit.profile_url,
                        known_for_department: hit.known_for_department,
                        known_for_titles: hit.known_for_titles,
                        library_count: 0,
                        popularity: hit.popularity,
                    },
                );
            }
        }

        // Cross-reference TMDB-returned people against local `people` table so library_count is exact
        // even if a person matched on TMDB via alias or non-ASCII accent.
        if !remote_only_tmdb_ids.is_empty() {
            let matched_local = people::Entity::find()
                .filter(people::Column::TmdbId.is_in(remote_only_tmdb_ids))
                .all(conn)
                .await?;
            for p in matched_local {
                local_person_ids.push(p.id);
                tmdb_by_person_id.insert(p.id, p.tmdb_id);
                if let Some(entry) = merged_by_tmdb.get_mut(&p.tmdb_id) {
                    entry.person_id = Some(PersonId::new(p.id));
                }
            }
        }

        // Count distinct local media items per matched person_id
        if !local_person_ids.is_empty() {
            let credit_rows = media_item_credits::Entity::find()
                .filter(media_item_credits::Column::PersonId.is_in(local_person_ids))
                .all(conn)
                .await?;
            let mut items_by_person: HashMap<i64, HashSet<i64>> = HashMap::new();
            for c in credit_rows {
                items_by_person
                    .entry(c.person_id)
                    .or_default()
                    .insert(c.media_item_id);
            }
            for (pid, items) in items_by_person {
                if let Some(&tmdb_id) = tmdb_by_person_id.get(&pid)
                    && let Some(entry) = merged_by_tmdb.get_mut(&tmdb_id)
                {
                    entry.library_count = items.len() as u64;
                }
            }
        }

        let mut results: Vec<PersonSearchResultView> = merged_by_tmdb.into_values().collect();
        let needle_lower = clean.to_lowercase();
        results.sort_by(|a, b| {
            let a_exact = a.name.to_lowercase() == needle_lower;
            let b_exact = b.name.to_lowercase() == needle_lower;
            b_exact
                .cmp(&a_exact)
                .then_with(|| (b.library_count > 0).cmp(&(a.library_count > 0)))
                .then_with(|| b.library_count.cmp(&a.library_count))
                .then_with(|| {
                    b.popularity
                        .partial_cmp(&a.popularity)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        results.truncate(limit);
        Ok(results)
    }

    /// Lists people present in local credits (optionally scoped to a library and filtered by name).
    /// Powers the Library filter bar's Person picker.
    pub async fn list_library_people(
        &self,
        library_id: Option<LibraryId>,
        search: Option<&str>,
        limit: u64,
    ) -> Result<Vec<LocalPersonSummaryView>, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();
        let limit = limit.clamp(1, MAX_LIBRARY_PEOPLE_LIMIT);

        let mut stmt = Query::select();
        stmt.column((people::Entity, people::Column::Id))
            .column((people::Entity, people::Column::TmdbId))
            .column((people::Entity, people::Column::Name))
            .column((people::Entity, people::Column::ProfileUrl))
            .column((people::Entity, people::Column::KnownForDepartment))
            .expr_as(
                Expr::col((
                    media_item_credits::Entity,
                    media_item_credits::Column::MediaItemId,
                ))
                .count_distinct()
                .cast_as(Alias::new("BIGINT")),
                Alias::new("media_count"),
            )
            .from(people::Entity)
            .inner_join(
                media_item_credits::Entity,
                Expr::col((
                    media_item_credits::Entity,
                    media_item_credits::Column::PersonId,
                ))
                .equals((people::Entity, people::Column::Id)),
            );

        if let Some(lib_id) = library_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(version_targets::Entity)
                .and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::MediaItemId,
                    ))
                    .equals((
                        media_item_credits::Entity,
                        media_item_credits::Column::MediaItemId,
                    )),
                )
                .and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::LibraryId,
                    ))
                    .eq(lib_id.as_i64()),
                );
            stmt.and_where(Expr::exists(sub));
        }

        if let Some(q) = search.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = escape_like_contains(&q.to_lowercase());
            stmt.and_where(
                Expr::col((people::Entity, people::Column::NormalizedName))
                    .like(LikeExpr::new(&pattern).escape('\\')),
            );
        }

        stmt.group_by_columns([
            (people::Entity, people::Column::Id),
            (people::Entity, people::Column::TmdbId),
            (people::Entity, people::Column::Name),
            (people::Entity, people::Column::ProfileUrl),
            (people::Entity, people::Column::KnownForDepartment),
        ])
        .order_by(Alias::new("media_count"), Order::Desc)
        .order_by((people::Entity, people::Column::Name), Order::Asc)
        .limit(limit);

        let rows = LocalPersonCountRow::find_by_statement(backend.build(&stmt))
            .all(conn)
            .await?;

        Ok(rows
            .into_iter()
            .map(|r| LocalPersonSummaryView {
                id: PersonId::new(r.id),
                tmdb_id: r.tmdb_id,
                name: r.name,
                profile_url: r.profile_url,
                known_for_department: r.known_for_department,
                media_count: std::cmp::Ord::max(r.media_count, 0) as u64,
            })
            .collect())
    }

    /// Loads a person's full profile and combined filmography (from TMDB, cached in memory),
    /// cross-referenced against the local catalog so each credit indicates whether it is in library
    /// along with best quality / monitoring status. Falls back to local credits when TMDB is
    /// unavailable.
    pub async fn get_person_detail(&self, tmdb_id: i32) -> Result<PersonDetailView, CoreError> {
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
                let cache_key = format!("tmdb:person:detail:{tmdb_id}:{}", meta.settings.language);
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

        if let Some(detail) = tmdb_detail {
            return self
                .hydrate_tmdb_person_detail(conn, detail, local_person)
                .await;
        }

        // Offline / TMDB-unconfigured fallback: build view from local `people` + `media_item_credits`.
        let Some(person) = local_person else {
            return Err(CoreError::NotFound(format!("Person {tmdb_id} not found")));
        };
        self.hydrate_local_only_person_detail(conn, person).await
    }

    async fn hydrate_tmdb_person_detail(
        &self,
        conn: &sea_orm::DatabaseConnection,
        detail: TmdbPersonDetails,
        local_person: Option<people::Model>,
    ) -> Result<PersonDetailView, CoreError> {
        // Cross-reference all TMDB credit IDs against local media_external_ids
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

fn target_priority(t: &version_targets::Model) -> (bool, bool, bool, i64) {
    (t.cutoff_met, t.file_count > 0, t.monitored, -t.id)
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use marquee_domain::{
        ExternalIdProvider, MediaType, MinimumAvailability, MonitorPreset, ScanProfileMode,
        SourceKind,
    };
    use marquee_integrations::http::HttpClientFactory;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::catalog::{CatalogService, UpsertMovieInput};
    use crate::config_store::ConfigStore;
    use crate::crypto::SecretKey;
    use crate::events::EventBus;
    use crate::libraries::{CreateLibraryInput, LibraryService};
    use crate::quality::QualityService;
    use crate::read_models::LibraryBrowseQuery;
    use crate::settings::{MetadataSettings, SettingsService, UpdateMetadataSettingsInput};
    use crate::targets::{CreateVersionTargetInput, TargetService};

    #[tokio::test]
    async fn credits_sync_person_search_detail_and_library_browse_filter() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/movie/693134"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 693134,
                "title": "Dune: Part Two",
                "release_date": "2024-02-27",
                "status": "Released",
                "runtime": 166,
                "credits": {
                    "cast": [
                        { "id": 1190668, "name": "Timothée Chalamet", "character": "Paul Atreides", "order": 0, "profile_path": "/tim.jpg" },
                        { "id": 505710, "name": "Zendaya", "character": "Chani", "order": 1, "profile_path": "/zen.jpg" }
                    ],
                    "crew": [
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Directing", "job": "Director", "profile_path": "/dv.jpg" },
                        { "id": 137427, "name": "Denis Villeneuve", "department": "Writing", "job": "Screenplay", "profile_path": "/dv.jpg" },
                        { "id": 947, "name": "Hans Zimmer", "department": "Sound", "job": "Original Music Composer", "profile_path": "/hz.jpg" },
                        { "id": 9999, "name": "Exec One", "department": "Production", "job": "Executive Producer" }
                    ]
                }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/person"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {
                        "id": 137427,
                        "name": "Denis Villeneuve",
                        "profile_path": "/dv.jpg",
                        "known_for_department": "Directing",
                        "popularity": 55.0,
                        "known_for": [{ "title": "Dune: Part Two" }, { "title": "Arrival" }]
                    },
                    {
                        "id": 525,
                        "name": "Christopher Nolan",
                        "profile_path": "/cn.jpg",
                        "known_for_department": "Directing",
                        "popularity": 80.0,
                        "known_for": [{ "title": "Oppenheimer" }]
                    }
                ]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/person/137427"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 137427,
                "name": "Denis Villeneuve",
                "biography": "Canadian filmmaker.",
                "birthday": "1967-10-03",
                "known_for_department": "Directing",
                "profile_path": "/dv.jpg",
                "external_ids": { "imdb_id": "nm0898288" },
                "combined_credits": {
                    "cast": [],
                    "crew": [
                        { "id": 693134, "media_type": "movie", "title": "Dune: Part Two", "release_date": "2024-02-27", "department": "Directing", "job": "Director", "popularity": 95.0 },
                        { "id": 329865, "media_type": "movie", "title": "Arrival", "release_date": "2016-11-10", "department": "Directing", "job": "Director", "popularity": 70.0 }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let db = crate::connect_migrate_and_bootstrap("sqlite::memory:").await.unwrap();
        let key = Arc::new(SecretKey::ephemeral_for_tests());
        let config = ConfigStore::new(db.clone(), key);
        let http = HttpClientFactory::new_default();
        let settings = SettingsService::new(config.clone(), http.clone());
        settings
            .update_metadata(UpdateMetadataSettingsInput {
                settings: MetadataSettings {
                    tmdb_base_url: server.uri(),
                    ..Default::default()
                },
                tmdb_api_key: Some(secrecy::SecretString::from("test-key".to_string())),
                tvdb_api_key: None,
                tvdb_pin: None,
                mdblist_api_key: None,
                trakt_client_secret: None,
            })
            .await
            .unwrap();

        let events = EventBus::new();
        let libraries = LibraryService::new(db.clone());
        let lib = libraries
            .create(CreateLibraryInput {
                name: "Movies".to_string(),
                media_type: MediaType::Movie,
                default_quality_profile_id: None,
                scan_quality_profile_mode: ScanProfileMode::None,
                scan_quality_profile_id: None,
                scan_label_mode: marquee_domain::ScanLabelMode::Auto,
                scan_custom_label: None,
                default_monitor_preset: MonitorPreset::All,
                default_minimum_availability: MinimumAvailability::Released,
                default_use_season_folders: false,
                monitor_on_scan: true,
                enabled: true,
                is_default: false,
                root_folders: vec!["/movies".to_string()],
                default_tag_ids: vec![],
            })
            .await
            .unwrap();
        let root_folder_id = lib.root_folders[0].id;

        let catalog = CatalogService::new(db.clone(), events.clone());
        let quality = QualityService::new(db.clone());
        let targets = TargetService::new(db.clone(), quality, config, events);

        let movie = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Dune: Part Two".to_string(),
                year: Some(2024),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "693134".to_string())],
                aliases: vec![],
                genres: vec![],
                synced_now: false,
            })
            .await
            .unwrap();

        let other_movie = catalog
            .upsert_movie(UpsertMovieInput {
                title: "Unrelated Film".to_string(),
                year: Some(2020),
                overview: None,
                status: Some("released".to_string()),
                poster_url: None,
                backdrop_url: None,
                runtime_mins: None,
                content_rating: None,
                original_language: None,
                collection_id: None,
                in_cinemas_date: None,
                digital_release_date: None,
                physical_release_date: None,
                external_ids: vec![(ExternalIdProvider::TmdbMovie, "111111".to_string())],
                aliases: vec![],
                genres: vec![],
                synced_now: false,
            })
            .await
            .unwrap();

        for mid in [movie.id, other_movie.id] {
            targets
                .create_target(CreateVersionTargetInput {
                    media_item_id: mid,
                    library_id: lib.id,
                    root_folder_id,
                    folder_path: format!("/movies/item-{}", mid.as_i64()),
                    label: "Default".to_string(),
                    quality_profile_id: None,
                    monitored: true,
                    minimum_availability: MinimumAvailability::Released,
                    use_season_folders: false,
                    monitor_preset: MonitorPreset::All,
                    monitor_new_items: marquee_domain::MonitorNewItems::All,
                    edition: None,
                    preferred_language: None,
                    source_kind: SourceKind::Manual,
                    tag_ids: vec![],
                    inherit_library_defaults: false,
                })
                .await
                .unwrap();
        }

        // 1. Refresh movie metadata from TMDB -> persists curated credits
        let tmdb = settings.tmdb_client().await.unwrap();
        let refreshed = catalog
            .refresh_metadata_with_tmdb(movie.id, &tmdb, None)
            .await
            .unwrap();
        assert_eq!(refreshed.credits.len(), 4);
        let dv = refreshed
            .credits
            .iter()
            .find(|c| c.tmdb_person_id == 137427)
            .expect("Denis Villeneuve synced");
        assert_eq!(dv.credit_type, "crew");
        assert_eq!(dv.job.as_deref(), Some("Director · Screenplay"));

        let rm = ReadModelService::new(db, settings);

        // 2. list_library_people returns credited people with count = 1
        let lib_people = rm.list_library_people(Some(lib.id), None, 20).await.unwrap();
        assert_eq!(lib_people.len(), 4);
        assert!(lib_people.iter().any(|p| p.tmdb_id == 137427 && p.media_count == 1));

        // 3. browse with person_id filters strictly to Denis Villeneuve's movie
        let browse_res = rm
            .browse(LibraryBrowseQuery {
                library_id: Some(lib.id),
                person_id: Some(dv.person_id),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(browse_res.total, 1);
        assert_eq!(browse_res.items[0].media_item_id, movie.id);

        // 4. search_people merges local counts with TMDB results
        let search_res = rm.search_people("Denis", 10).await.unwrap();
        let dv_hit = search_res
            .iter()
            .find(|p| p.tmdb_id == 137427)
            .expect("Denis in search");
        assert_eq!(dv_hit.library_count, 1);
        assert_eq!(dv_hit.person_id, Some(dv.person_id));

        // 5. get_person_detail returns both In Library (Dune: Part Two) and Not in Library (Arrival)
        let detail = rm.get_person_detail(137427).await.unwrap();
        assert_eq!(detail.in_library_count, 1);
        assert_eq!(detail.total_credits_count, 2);
        let dune_credit = detail.credits.iter().find(|c| c.tmdb_id == 693134).unwrap();
        assert!(dune_credit.in_library);
        assert_eq!(dune_credit.media_item_id, Some(movie.id));
        let arrival_credit = detail.credits.iter().find(|c| c.tmdb_id == 329865).unwrap();
        assert!(!arrival_credit.in_library);
        assert_eq!(arrival_credit.media_item_id, None);
    }
}
