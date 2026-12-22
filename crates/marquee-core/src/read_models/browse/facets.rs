//! Disjunctive SQL facet counts and alphabetical scrubber queries for library browse.
//!
//! Owns `query_browse_facets`, `query_monitored_counts`, and `query_browse_scrubber`.
//! Does *not* own filter compilation (`browse::filters`) or paginated item queries (`browse::mod`).
//! Invariant: runs all 7 independent read-only facet queries concurrently via `tokio::try_join!`
//! on the `ReadDb` pool with SQLite + PostgreSQL parity.

use std::collections::BTreeMap;

use marquee_db::entities::{media_items, version_targets};
use sea_orm::sea_query::{Alias, Expr, SimpleExpr};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::error::CoreError;
use crate::read_models::types::{BrowseFacets, FacetBucket, ScrubberBucket, SortDirection};

use super::filters::{BrowseFilterScope, BrowseSqlFilters, sql_sort_title_initial_expr};

pub(super) async fn query_browse_facets(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
) -> Result<BrowseFacets, CoreError> {
    let (
        media_types,
        statuses,
        resolutions,
        hdr_formats,
        content_ratings,
        labels,
        (monitored_count, unmonitored_count),
    ) = tokio::try_join!(
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_media_type: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((media_items::Entity, media_items::Column::MediaType)),
            false,
        ),
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_status: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((media_items::Entity, media_items::Column::Status)),
            false,
        ),
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_res: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((
                version_targets::Entity,
                version_targets::Column::BestResolution,
            )),
            true,
        ),
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_hdr: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((version_targets::Entity, version_targets::Column::BestHdr)),
            true,
        ),
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_content_rating: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((media_items::Entity, media_items::Column::ContentRating)),
            true,
        ),
        query_facet_buckets(
            conn,
            filters,
            BrowseFilterScope {
                include_label: false,
                ..BrowseFilterScope::WITHOUT_STARTS_WITH
            },
            Expr::col((version_targets::Entity, version_targets::Column::Label)),
            true,
        ),
        query_monitored_counts(conn, filters),
    )?;

    Ok(BrowseFacets {
        media_types,
        resolutions,
        hdr_formats,
        content_ratings,
        statuses,
        labels,
        monitored_count,
        unmonitored_count,
    })
}

async fn query_monitored_counts(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
) -> Result<(u64, u64), CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let mut mon_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
    mon_stmt
        .expr_as(
            Expr::case(
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::Monitored,
                ))
                .eq(true),
                1,
            )
            .finally(0)
            .sum()
            .if_null(0)
            .cast_as(Alias::new("BIGINT")),
            Alias::new("monitored_count"),
        )
        .expr_as(
            Expr::case(
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::Monitored,
                ))
                .eq(false),
                1,
            )
            .finally(0)
            .sum()
            .if_null(0)
            .cast_as(Alias::new("BIGINT")),
            Alias::new("unmonitored_count"),
        );

    Ok(match conn.query_one_raw(backend.build(&mon_stmt)).await? {
        Some(row) => (
            std::cmp::max(row.try_get_by_index::<i64>(0).unwrap_or(0), 0) as u64,
            std::cmp::max(row.try_get_by_index::<i64>(1).unwrap_or(0), 0) as u64,
        ),
        None => (0, 0),
    })
}

async fn query_facet_buckets(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
    scope: BrowseFilterScope,
    col_expr: SimpleExpr,
    skip_nulls: bool,
) -> Result<Vec<FacetBucket>, CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let mut stmt = filters.base_select(scope);
    if skip_nulls {
        stmt.and_where(Expr::expr(col_expr.clone()).is_not_null());
    }
    stmt.expr_as(col_expr.clone(), Alias::new("val"))
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Id))
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        )
        .add_group_by([col_expr]);

    let rows = conn.query_all_raw(backend.build(&stmt)).await?;
    let mut map: BTreeMap<String, u64> = BTreeMap::new();
    for row in rows {
        let val: Option<String> = row.try_get_by_index(0).ok();
        let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
        if let Some(v) = val
            && cnt > 0
        {
            *map.entry(v).or_insert(0) += cnt as u64;
        }
    }
    Ok(map
        .into_iter()
        .map(|(value, count)| FacetBucket { value, count })
        .collect())
}

pub(super) async fn query_browse_scrubber(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
    sort_dir: SortDirection,
) -> Result<Vec<ScrubberBucket>, CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let initial_expr = sql_sort_title_initial_expr();
    let mut scrub_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
    scrub_stmt
        .expr_as(initial_expr.clone(), Alias::new("initial"))
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Id))
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        )
        .add_group_by([initial_expr]);

    let rows = conn.query_all_raw(backend.build(&scrub_stmt)).await?;
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for row in rows {
        let raw_initial: String = row.try_get_by_index(0).unwrap_or_default();
        let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
        if cnt > 0 {
            *counts.entry(scrubber_letter(&raw_initial)).or_insert(0) += cnt as u64;
        }
    }
    Ok(build_scrubber_buckets(counts, sort_dir))
}

fn scrubber_letter(sort_title: &str) -> String {
    match sort_title.trim().chars().next() {
        Some(ch) if ch.is_ascii_alphabetic() => ch.to_ascii_uppercase().to_string(),
        _ => "#".to_string(),
    }
}

fn build_scrubber_buckets(
    mut counts: BTreeMap<String, u64>,
    sort_dir: SortDirection,
) -> Vec<ScrubberBucket> {
    let mut ordered: Vec<(String, u64)> = Vec::with_capacity(counts.len());
    let hash_count = counts.remove("#");
    match sort_dir {
        SortDirection::Asc => {
            if let Some(hc) = hash_count {
                ordered.push(("#".to_string(), hc));
            }
            ordered.extend(counts);
        }
        SortDirection::Desc => {
            ordered.extend(counts.into_iter().rev());
            if let Some(hc) = hash_count {
                ordered.push(("#".to_string(), hc));
            }
        }
    }
    let mut buckets = Vec::with_capacity(ordered.len());
    let mut offset = 0u64;
    for (letter, count) in ordered {
        buckets.push(ScrubberBucket {
            letter,
            count,
            offset,
        });
        offset += count;
    }
    buckets
}
