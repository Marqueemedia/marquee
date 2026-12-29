//! Read-only local + external (TMDB/TVDB) movie/series lookup and TV enrichment.
//!
//! Owns shared lookup validation, local catalog search, `IN`-chunked external-ID hydration, and
//! submodule wiring for `movies`, `series`, and `enrichment`. Does *not* own Discover shelves
//! (`super::discover`) or DB writes.
//! Invariants: validates positive external IDs and bounded query lengths; lowercases IMDb IDs
//! before local lookup; chunks SQL `IN` clauses by `IN_CHUNK_SIZE`.

mod enrichment;
mod movies;
mod series;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap};

use marquee_db::entities::{media_aliases, media_external_ids, media_items};
use marquee_domain::{ExternalIdProvider, MediaItemId};
use sea_orm::sea_query::{Expr, Query};
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use super::IN_CHUNK_SIZE;
use super::browse::sql_flexible_text_match;
use super::types::LookupResultView;
use crate::error::CoreError;

pub(super) const LOCAL_LOOKUP_LIMIT: u64 = 25;
pub(super) const MAX_LOOKUP_QUERY_CHARS: usize = 256;

pub(super) fn validate_lookup_inputs(
    term: Option<&str>,
    tvdb_id: Option<i32>,
    tmdb_id: Option<i32>,
    imdb_id: Option<&str>,
) -> Result<(), CoreError> {
    if let Some(tid) = tmdb_id
        && tid <= 0
    {
        return Err(CoreError::validation(
            "tmdb_id must be a positive integer",
            Some("tmdb_id"),
        ));
    }
    if let Some(tvdb) = tvdb_id
        && tvdb <= 0
    {
        return Err(CoreError::validation(
            "tvdb_id must be a positive integer",
            Some("tvdb_id"),
        ));
    }
    if let Some(t) = term
        && t.trim().chars().count() > MAX_LOOKUP_QUERY_CHARS
    {
        return Err(CoreError::validation(
            format!("Lookup term cannot exceed {MAX_LOOKUP_QUERY_CHARS} characters"),
            Some("term"),
        ));
    }
    if let Some(i) = imdb_id
        && i.trim().chars().count() > 64
    {
        return Err(CoreError::validation(
            "imdb_id cannot exceed 64 characters",
            Some("imdb_id"),
        ));
    }
    Ok(())
}

pub(super) async fn populate_local_ids_by_external(
    conn: &sea_orm::DatabaseConnection,
    provider: ExternalIdProvider,
    results: &mut [LookupResultView],
) -> Result<(), CoreError> {
    let unresolved_ids: Vec<String> = results
        .iter()
        .filter(|r| r.local_media_item_id.is_none())
        .filter_map(|r| match provider {
            ExternalIdProvider::Tvdb => r.tvdb_id.filter(|&id| id > 0).map(|id| id.to_string()),
            _ => r.tmdb_id.filter(|&id| id > 0).map(|id| id.to_string()),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if unresolved_ids.is_empty() {
        return Ok(());
    }
    let mut local_by_id: HashMap<i32, MediaItemId> = HashMap::new();
    for chunk in unresolved_ids.chunks(IN_CHUNK_SIZE) {
        let ext_rows = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::Provider.eq(provider.as_str()))
            .filter(media_external_ids::Column::ExternalId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for r in ext_rows {
            if let Ok(eid) = r.external_id.parse::<i32>() {
                local_by_id.insert(eid, MediaItemId::new(r.media_item_id));
            }
        }
    }
    for res in results {
        let key = match provider {
            ExternalIdProvider::Tvdb => res.tvdb_id,
            _ => res.tmdb_id,
        };
        if res.local_media_item_id.is_none()
            && let Some(eid) = key
            && let Some(&mid) = local_by_id.get(&eid)
        {
            res.local_media_item_id = Some(mid);
        }
    }
    Ok(())
}

pub(super) async fn search_local_media_items(
    conn: &sea_orm::DatabaseConnection,
    media_types: &[&str],
    term: &str,
) -> Result<Vec<media_items::Model>, CoreError> {
    let alias_subquery = Query::select()
        .column(media_aliases::Column::MediaItemId)
        .from(media_aliases::Entity)
        .and_where(sql_flexible_text_match(
            Expr::col(media_aliases::Column::NormalizedAlias),
            term,
        ))
        .to_owned();

    let rows = media_items::Entity::find()
        .filter(media_items::Column::MediaType.is_in(media_types.iter().copied()))
        .filter(
            Condition::any()
                .add(sql_flexible_text_match(
                    Expr::col(media_items::Column::Title),
                    term,
                ))
                .add(sql_flexible_text_match(
                    Expr::col(media_items::Column::SortTitle),
                    term,
                ))
                .add(media_items::Column::Id.in_subquery(alias_subquery)),
        )
        .order_by_asc(media_items::Column::SortTitle)
        .order_by_asc(media_items::Column::Id)
        .limit(LOCAL_LOOKUP_LIMIT)
        .all(conn)
        .await?;
    Ok(rows)
}

pub(super) async fn fetch_external_ids_map(
    conn: &sea_orm::DatabaseConnection,
    item_ids: &[i64],
) -> Result<HashMap<i64, Vec<media_external_ids::Model>>, CoreError> {
    let mut ext_map: HashMap<i64, Vec<media_external_ids::Model>> = HashMap::new();
    for chunk in item_ids.chunks(IN_CHUNK_SIZE) {
        let exts = media_external_ids::Entity::find()
            .filter(media_external_ids::Column::MediaItemId.is_in(chunk.to_vec()))
            .all(conn)
            .await?;
        for e in exts {
            ext_map.entry(e.media_item_id).or_default().push(e);
        }
    }
    Ok(ext_map)
}
