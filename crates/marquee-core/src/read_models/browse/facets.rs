//! Disjunctive SQL facet counts and alphabetical scrubber queries for library browse.
//!
//! Owns `query_browse_facets`, `query_monitored_counts`, and `query_browse_scrubber`.
//! Does *not* own filter compilation (`browse::filters`) or paginated item queries (`browse::mod`).
//! Invariant: runs facet queries in bounded waves so SQLite `ReadDb` pool slots are not starved;
//! tracks leading ASCII non-letters separately from trailing non-ASCII initials for exact offsets.

use std::collections::BTreeMap;

use marquee_db::entities::{media_items, version_targets};
use sea_orm::sea_query::{Alias, Expr, SimpleExpr};
use sea_orm::{ConnectionTrait, DatabaseConnection};

use crate::error::CoreError;
use crate::read_models::types::{BrowseFacets, FacetBucket, ScrubberBucket, SortDirection};

use super::filters::{BrowseFilterScope, BrowseSqlFilters};
use super::text_match::sql_sort_title_initial_expr;

pub(super) async fn query_browse_facets(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
) -> Result<BrowseFacets, CoreError> {
    // Run in two small waves so a single browse request never occupies 7/8 SQLite read connections.
    let (media_types, statuses, resolutions, hdr_formats) = tokio::try_join!(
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
    )?;
    let (content_ratings, labels, (monitored_count, unmonitored_count)) = tokio::try_join!(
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
    let mut mon_stmt = filters.base_select(BrowseFilterScope {
        include_monitored: false,
        ..BrowseFilterScope::WITHOUT_STARTS_WITH
    });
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
    // Fold mixed-case values together (keeping the highest-count display casing) so facet counts
    // match the case-insensitive LOWER(...) filter predicates.
    let mut merged: BTreeMap<String, (String, u64, u64)> = BTreeMap::new();
    for row in rows {
        let val: Option<String> = row.try_get_by_index(0).ok();
        let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
        if let Some(v) = val
            && cnt > 0
        {
            let count = cnt as u64;
            let key = v.to_lowercase();
            merged
                .entry(key)
                .and_modify(|(best_label, best_cnt, total)| {
                    *total += count;
                    if count > *best_cnt {
                        *best_label = v.clone();
                        *best_cnt = count;
                    }
                })
                .or_insert((v, count, count));
        }
    }
    Ok(merged
        .into_values()
        .map(|(value, _, count)| FacetBucket { value, count })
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
    let mut alpha_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut leading_hash_count = 0u64;
    let mut trailing_non_ascii_count = 0u64;

    for row in rows {
        let raw_initial: String = row.try_get_by_index(0).unwrap_or_default();
        let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
        if cnt <= 0 {
            continue;
        }
        let n = cnt as u64;
        match raw_initial.trim().chars().next() {
            Some(ch) if ch.is_ascii_alphabetic() => {
                *alpha_counts
                    .entry(ch.to_ascii_uppercase().to_string())
                    .or_insert(0) += n;
            }
            Some(ch) if ch.is_ascii() => {
                leading_hash_count += n;
            }
            Some(_) => {
                trailing_non_ascii_count += n;
            }
            None => {
                leading_hash_count += n;
            }
        }
    }
    Ok(build_scrubber_buckets(
        alpha_counts,
        leading_hash_count,
        trailing_non_ascii_count,
        sort_dir,
    ))
}

fn build_scrubber_buckets(
    alpha_counts: BTreeMap<String, u64>,
    leading_hash_count: u64,
    trailing_non_ascii_count: u64,
    sort_dir: SortDirection,
) -> Vec<ScrubberBucket> {
    let total_hash = leading_hash_count + trailing_non_ascii_count;
    let mut buckets = Vec::with_capacity(alpha_counts.len() + usize::from(total_hash > 0));
    match sort_dir {
        SortDirection::Asc => {
            if total_hash > 0 {
                buckets.push(ScrubberBucket {
                    letter: "#".to_string(),
                    count: total_hash,
                    offset: 0,
                });
            }
            // SQL ORDER BY LOWER(sort_title) ASC sorts ASCII digits/punctuation (< 'a') before 'A'
            // and non-ASCII characters (> 'z') after 'Z', so only leading_hash_count shifts A..Z.
            let mut offset = leading_hash_count;
            for (letter, count) in alpha_counts {
                buckets.push(ScrubberBucket {
                    letter,
                    count,
                    offset,
                });
                offset += count;
            }
        }
        SortDirection::Desc => {
            let mut offset = trailing_non_ascii_count;
            for (letter, count) in alpha_counts.into_iter().rev() {
                buckets.push(ScrubberBucket {
                    letter,
                    count,
                    offset,
                });
                offset += count;
            }
            if total_hash > 0 {
                buckets.push(ScrubberBucket {
                    letter: "#".to_string(),
                    count: total_hash,
                    offset: if leading_hash_count > 0 {
                        offset
                    } else {
                        0
                    },
                });
            }
        }
    }
    buckets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubber_offsets_ignore_trailing_non_ascii_titles_in_asc_order() {
        let mut alpha = BTreeMap::new();
        alpha.insert("A".to_string(), 3);
        alpha.insert("M".to_string(), 2);
        let buckets = build_scrubber_buckets(alpha, 1, 5, SortDirection::Asc);
        assert_eq!(buckets[0].letter, "#");
        assert_eq!(buckets[0].count, 6);
        assert_eq!(buckets[0].offset, 0);
        assert_eq!(buckets[1].letter, "A");
        assert_eq!(buckets[1].offset, 1);
        assert_eq!(buckets[2].letter, "M");
        assert_eq!(buckets[2].offset, 4);
    }
}
