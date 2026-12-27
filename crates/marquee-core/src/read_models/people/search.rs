//! Read-only people search (`search_people`) and local library cast/crew picker (`list_library_people`).
//!
//! Owns local + TMDB merged search with SQL grouped `COUNT(DISTINCT media_item_id)` counts.
//! Does *not* own full person detail/filmography hydration (`people::detail`).
//! Invariants: strictly `ReadDb`; cache keys include `tmdb_cache_key_prefix`; chunks SQL `IN` at 500.

use std::collections::HashMap;

use marquee_db::entities::{media_item_credits, people, version_targets};
use marquee_domain::{LibraryId, PersonId};
use marquee_integrations::http::redact_urls_in_text;
use marquee_integrations::metadata::TmdbPersonSearchResult;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Func, LikeExpr, Order, Query};
use sea_orm::{
    ColumnTrait, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, QuerySelect,
};

use super::{LOCAL_PERSON_SEARCH_LIMIT, MAX_LIBRARY_PEOPLE_LIMIT, MAX_PERSON_SEARCH_CHARS};
use crate::error::CoreError;
use crate::read_models::browse::escape_like_contains;
use crate::read_models::types::{LocalPersonSummaryView, PersonSearchResultView};
use crate::read_models::{IN_CHUNK_SIZE, ReadModelService, tmdb_cache_key_prefix};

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
        if clean.chars().count() > MAX_PERSON_SEARCH_CHARS {
            return Err(CoreError::validation(
                format!("Search term cannot exceed {MAX_PERSON_SEARCH_CHARS} characters"),
                Some("q"),
            ));
        }
        let limit = limit.clamp(1, 50) as usize;
        let conn = self.db.read().conn();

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

        let meta = self.settings.get_metadata().await?;
        let tmdb_hits: Vec<TmdbPersonSearchResult> =
            if let Ok(client) = self.settings.tmdb_client().await {
                let prefix =
                    tmdb_cache_key_prefix(&meta.tmdb_mode, Some(&meta.settings.tmdb_base_url));
                let cache_key = format!(
                    "tmdb:person:search:{prefix}:{}:{}:{}",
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

        for chunk in remote_only_tmdb_ids.chunks(IN_CHUNK_SIZE) {
            let matched_local = people::Entity::find()
                .filter(people::Column::TmdbId.is_in(chunk.to_vec()))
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

        local_person_ids.sort_unstable();
        local_person_ids.dedup();
        for chunk in local_person_ids.chunks(IN_CHUNK_SIZE) {
            let counts: Vec<(i64, i64)> = media_item_credits::Entity::find()
                .select_only()
                .column(media_item_credits::Column::PersonId)
                .expr_as(
                    Func::count_distinct(Expr::col(media_item_credits::Column::MediaItemId))
                        .cast_as(Alias::new("BIGINT")),
                    "media_count",
                )
                .filter(media_item_credits::Column::PersonId.is_in(chunk.to_vec()))
                .group_by(media_item_credits::Column::PersonId)
                .into_tuple::<(i64, i64)>()
                .all(conn)
                .await?;
            for (pid, cnt) in counts {
                if let Some(&tmdb_id) = tmdb_by_person_id.get(&pid)
                    && let Some(entry) = merged_by_tmdb.get_mut(&tmdb_id)
                {
                    entry.library_count = std::cmp::Ord::max(cnt, 0) as u64;
                }
            }
        }

        let needle_lower = clean.to_lowercase();
        let mut keyed: Vec<(bool, PersonSearchResultView)> = merged_by_tmdb
            .into_values()
            .map(|entry| (entry.name.to_lowercase() == needle_lower, entry))
            .collect();
        keyed.sort_by(|(a_exact, a), (b_exact, b)| {
            b_exact
                .cmp(a_exact)
                .then_with(|| (b.library_count > 0).cmp(&(a.library_count > 0)))
                .then_with(|| b.library_count.cmp(&a.library_count))
                .then_with(|| {
                    b.popularity
                        .partial_cmp(&a.popularity)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(keyed.into_iter().take(limit).map(|(_, e)| e).collect())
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
}
