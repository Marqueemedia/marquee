//! Strictly read-only (`ReadDb`) wanted-missing and wanted-cutoff-unmet SQL projections.
//!
//! Owns `ReadModelService::wanted_missing` and `ReadModelService::wanted_cutoff` across
//! `version_targets`, `version_target_episodes`, `episodes`, and `movie_details`. Does *not* own
//! automated missing/upgrade searches (`acquisition`) or rollup maintenance (`marquee_db::rollups`).
//! Invariants: filters, sorts, counts, and paginates entirely in SQL via dual SQLite/PostgreSQL
//! `UNION ALL` queries so large libraries never amplify RAM.

use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{
    episodes, media_items, movie_details, version_target_episodes, version_targets,
};
use marquee_domain::{EpisodeId, LibraryId, MediaItemId, MediaType, VersionTargetId};
use sea_orm::sea_query::{
    Alias, Asterisk, Expr, Func, NullOrdering, Order, Query, SelectStatement, UnionType,
};
use sea_orm::{ConnectionTrait, FromQueryResult};

use super::types::{WantedFilter, WantedItemView, WantedPageResponse};
use super::{MAX_PAGE_NUMBER, ReadModelService};
use crate::error::CoreError;

#[derive(Debug, FromQueryResult)]
struct WantedSqlRow {
    version_target_id: i64,
    media_item_id: i64,
    library_id: i64,
    media_type: String,
    title: String,
    year: Option<i32>,
    poster_url: Option<String>,
    episode_id: Option<i64>,
    season_number: Option<i32>,
    episode_number: Option<i32>,
    episode_title: Option<String>,
    air_date: Option<String>,
    best_resolution: Option<String>,
    cutoff_met: bool,
}

impl WantedSqlRow {
    fn into_view(self) -> WantedItemView {
        WantedItemView {
            version_target_id: VersionTargetId::new(self.version_target_id),
            media_item_id: MediaItemId::new(self.media_item_id),
            library_id: LibraryId::new(self.library_id),
            media_type: MediaType::from_str(&self.media_type).unwrap_or(MediaType::Movie),
            title: self.title,
            year: self.year,
            poster_url: self.poster_url,
            poster_rev: None,
            episode_id: self.episode_id.map(EpisodeId::new),
            season_number: self.season_number,
            episode_number: self.episode_number,
            episode_title: self.episode_title,
            air_date: self.air_date,
            best_resolution: self.best_resolution,
            cutoff_met: self.cutoff_met,
        }
    }
}

fn push_common_wanted_columns_movie(stmt: &mut SelectStatement, cutoff_col_expr: sea_orm::sea_query::SimpleExpr) {
    stmt.expr_as(
        Expr::col((version_targets::Entity, version_targets::Column::Id)),
        Alias::new("version_target_id"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Id)),
        Alias::new("media_item_id"),
    )
    .expr_as(
        Expr::col((version_targets::Entity, version_targets::Column::LibraryId)),
        Alias::new("library_id"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::MediaType)),
        Alias::new("media_type"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Title)),
        Alias::new("title"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Year)),
        Alias::new("year"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::PosterUrl)),
        Alias::new("poster_url"),
    )
    .expr_as(Expr::cust("CAST(NULL AS BIGINT)"), Alias::new("episode_id"))
    .expr_as(
        Expr::cust("CAST(NULL AS INTEGER)"),
        Alias::new("season_number"),
    )
    .expr_as(
        Expr::cust("CAST(NULL AS INTEGER)"),
        Alias::new("episode_number"),
    )
    .expr_as(
        Expr::cust("CAST(NULL AS TEXT)"),
        Alias::new("episode_title"),
    )
    .expr_as(Expr::cust("CAST(NULL AS TEXT)"), Alias::new("air_date"))
    .expr_as(
        Expr::col((
            version_targets::Entity,
            version_targets::Column::BestResolution,
        )),
        Alias::new("best_resolution"),
    )
    .expr_as(cutoff_col_expr, Alias::new("cutoff_met"));
}

fn push_common_wanted_columns_episode(stmt: &mut SelectStatement, cutoff_col_expr: sea_orm::sea_query::SimpleExpr) {
    stmt.expr_as(
        Expr::col((version_targets::Entity, version_targets::Column::Id)),
        Alias::new("version_target_id"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Id)),
        Alias::new("media_item_id"),
    )
    .expr_as(
        Expr::col((version_targets::Entity, version_targets::Column::LibraryId)),
        Alias::new("library_id"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::MediaType)),
        Alias::new("media_type"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Title)),
        Alias::new("title"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::Year)),
        Alias::new("year"),
    )
    .expr_as(
        Expr::col((media_items::Entity, media_items::Column::PosterUrl)),
        Alias::new("poster_url"),
    )
    .expr_as(
        Expr::col((episodes::Entity, episodes::Column::Id)),
        Alias::new("episode_id"),
    )
    .expr_as(
        Expr::col((episodes::Entity, episodes::Column::SeasonNumber)),
        Alias::new("season_number"),
    )
    .expr_as(
        Expr::col((episodes::Entity, episodes::Column::EpisodeNumber)),
        Alias::new("episode_number"),
    )
    .expr_as(
        Expr::col((episodes::Entity, episodes::Column::Title)),
        Alias::new("episode_title"),
    )
    .expr_as(
        Expr::col((episodes::Entity, episodes::Column::AirDate)),
        Alias::new("air_date"),
    )
    .expr_as(
        Expr::col((
            version_targets::Entity,
            version_targets::Column::BestResolution,
        )),
        Alias::new("best_resolution"),
    )
    .expr_as(cutoff_col_expr, Alias::new("cutoff_met"));
}

fn build_missing_union(
    filter: &WantedFilter,
    allowed_types: &Option<Vec<MediaType>>,
    today: &str,
) -> Option<SelectStatement> {
    use sea_orm::sea_query::ExprTrait as _;
    let include_movies = allowed_types
        .as_ref()
        .is_none_or(|ts| ts.contains(&MediaType::Movie));
    let ep_types: Vec<&'static str> = match allowed_types {
        None => vec![MediaType::Series.as_str(), MediaType::Anime.as_str()],
        Some(ts) => ts
            .iter()
            .filter(|m| **m != MediaType::Movie)
            .map(|m| m.as_str())
            .collect(),
    };

    let movie_stmt = if include_movies {
        let mut s = Query::select();
        push_common_wanted_columns_movie(
            &mut s,
            Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)),
        );
        s.from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .left_join(
                movie_details::Entity,
                Expr::col((movie_details::Entity, movie_details::Column::MediaItemId))
                    .equals((media_items::Entity, media_items::Column::Id)),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(true),
            )
            .and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType))
                    .eq(MediaType::Movie.as_str()),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::FileCount)).eq(0),
            );
        if let Some(lib_id) = filter.library_id {
            s.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        if !filter.include_unreleased {
            let dig = Func::cust(Alias::new("TRIM")).arg(
                Expr::col((movie_details::Entity, movie_details::Column::DigitalReleaseDate))
                    .if_null(""),
            );
            let phys = Func::cust(Alias::new("TRIM")).arg(
                Expr::col((movie_details::Entity, movie_details::Column::PhysicalReleaseDate))
                    .if_null(""),
            );
            let cin = Func::cust(Alias::new("TRIM")).arg(
                Expr::col((movie_details::Entity, movie_details::Column::InCinemasDate))
                    .if_null(""),
            );
            let has_any_date = Expr::expr(dig.clone())
                .ne("")
                .or(Expr::expr(phys.clone()).ne(""))
                .or(Expr::expr(cin.clone()).ne(""));
            let any_released_date = Expr::expr(dig.clone())
                .ne("")
                .and(Expr::expr(dig).lte(today))
                .or(Expr::expr(phys.clone())
                    .ne("")
                    .and(Expr::expr(phys).lte(today)))
                .or(Expr::expr(cin.clone())
                    .ne("")
                    .and(Expr::expr(cin).lte(today)));
            let status_released = Expr::expr(Func::lower(Func::cust(Alias::new("TRIM")).arg(
                Expr::col((media_items::Entity, media_items::Column::Status)),
            )))
            .is_not_in(["announced", "tba", "in_production", "planned"]);
            s.and_where(
                has_any_date
                    .clone()
                    .and(any_released_date)
                    .or(has_any_date.not().and(status_released)),
            );
        }
        Some(s)
    } else {
        None
    };

    let ep_stmt = if !ep_types.is_empty() {
        let mut s = Query::select();
        push_common_wanted_columns_episode(
            &mut s,
            Expr::col((
                version_target_episodes::Entity,
                version_target_episodes::Column::CutoffMet,
            )),
        );
        s.from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .inner_join(
                version_target_episodes::Entity,
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::VersionTargetId,
                ))
                .equals((version_targets::Entity, version_targets::Column::Id)),
            )
            .inner_join(
                episodes::Entity,
                Expr::col((episodes::Entity, episodes::Column::Id)).equals((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::EpisodeId,
                )),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(true),
            )
            .and_where(
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::MissingMonitoredCount,
                ))
                .gt(0),
            )
            .and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).is_in(ep_types),
            )
            .and_where(
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::Monitored,
                ))
                .eq(true),
            )
            .and_where(
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::HasFile,
                ))
                .eq(false),
            );
        if let Some(lib_id) = filter.library_id {
            s.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        if !filter.include_unreleased {
            let trimmed_air = Func::cust(Alias::new("TRIM"))
                .arg(Expr::col((episodes::Entity, episodes::Column::AirDate)));
            s.and_where(Expr::col((episodes::Entity, episodes::Column::AirDate)).is_not_null())
                .and_where(Expr::expr(trimmed_air.clone()).ne(""))
                .and_where(Expr::expr(trimmed_air).lte(today));
        }
        Some(s)
    } else {
        None
    };

    match (movie_stmt, ep_stmt) {
        (Some(mut m), Some(e)) => {
            m.union(UnionType::All, e);
            Some(m)
        }
        (Some(m), None) => Some(m),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

fn build_cutoff_union(
    filter: &WantedFilter,
    allowed_types: &Option<Vec<MediaType>>,
) -> Option<SelectStatement> {
    use sea_orm::sea_query::ExprTrait as _;
    let include_movies = allowed_types
        .as_ref()
        .is_none_or(|ts| ts.contains(&MediaType::Movie));
    let ep_types: Vec<&'static str> = match allowed_types {
        None => vec![MediaType::Series.as_str(), MediaType::Anime.as_str()],
        Some(ts) => ts
            .iter()
            .filter(|m| **m != MediaType::Movie)
            .map(|m| m.as_str())
            .collect(),
    };

    let movie_stmt = if include_movies {
        let mut s = Query::select();
        push_common_wanted_columns_movie(&mut s, Expr::val(false));
        s.from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(true),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::FileCount)).gt(0),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)).eq(false),
            )
            .and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType))
                    .eq(MediaType::Movie.as_str()),
            );
        if let Some(lib_id) = filter.library_id {
            s.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        Some(s)
    } else {
        None
    };

    let ep_stmt = if !ep_types.is_empty() {
        let mut s = Query::select();
        push_common_wanted_columns_episode(&mut s, Expr::val(false));
        s.from(version_targets::Entity)
            .inner_join(
                media_items::Entity,
                Expr::col((media_items::Entity, media_items::Column::Id))
                    .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
            )
            .inner_join(
                version_target_episodes::Entity,
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::VersionTargetId,
                ))
                .equals((version_targets::Entity, version_targets::Column::Id)),
            )
            .inner_join(
                episodes::Entity,
                Expr::col((episodes::Entity, episodes::Column::Id)).equals((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::EpisodeId,
                )),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(true),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::FileCount)).gt(0),
            )
            .and_where(
                Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)).eq(false),
            )
            .and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).is_in(ep_types),
            )
            .and_where(
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::Monitored,
                ))
                .eq(true),
            )
            .and_where(
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::HasFile,
                ))
                .eq(true),
            )
            .and_where(
                Expr::col((
                    version_target_episodes::Entity,
                    version_target_episodes::Column::CutoffMet,
                ))
                .eq(false),
            );
        if let Some(lib_id) = filter.library_id {
            s.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                    .eq(lib_id.as_i64()),
            );
        }
        Some(s)
    } else {
        None
    };

    match (movie_stmt, ep_stmt) {
        (Some(mut m), Some(e)) => {
            m.union(UnionType::All, e);
            Some(m)
        }
        (Some(m), None) => Some(m),
        (None, Some(e)) => Some(e),
        (None, None) => None,
    }
}

async fn execute_wanted_page(
    conn: &sea_orm::DatabaseConnection,
    union_stmt: SelectStatement,
    filter: &WantedFilter,
    sort_by_air_date_desc: bool,
) -> Result<WantedPageResponse, CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let page = filter.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
    let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
    let offset = (page - 1).saturating_mul(page_size);

    let mut count_stmt = Query::select();
    count_stmt
        .expr_as(
            Expr::col(Asterisk)
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("cnt"),
        )
        .from_subquery(union_stmt.clone(), Alias::new("w"));
    let total = conn
        .query_one_raw(backend.build(&count_stmt))
        .await?
        .map(|row| std::cmp::Ord::max(row.try_get_by_index::<i64>(0).unwrap_or(0), 0) as u64)
        .unwrap_or(0);
    if total == 0 || offset >= total {
        return Ok(WantedPageResponse {
            items: Vec::new(),
            total,
            page,
            page_size,
            has_more: false,
        });
    }

    let mut page_stmt = Query::select();
    page_stmt
        .columns([
            Alias::new("version_target_id"),
            Alias::new("media_item_id"),
            Alias::new("library_id"),
            Alias::new("media_type"),
            Alias::new("title"),
            Alias::new("year"),
            Alias::new("poster_url"),
            Alias::new("episode_id"),
            Alias::new("season_number"),
            Alias::new("episode_number"),
            Alias::new("episode_title"),
            Alias::new("air_date"),
            Alias::new("best_resolution"),
            Alias::new("cutoff_met"),
        ])
        .from_subquery(union_stmt, Alias::new("w"));
    if sort_by_air_date_desc {
        page_stmt.order_by_with_nulls(Alias::new("air_date"), Order::Desc, NullOrdering::Last);
    }
    page_stmt
        .order_by_expr(Func::lower(Expr::col(Alias::new("title"))).into(), Order::Asc)
        .order_by_with_nulls(Alias::new("season_number"), Order::Asc, NullOrdering::First)
        .order_by_with_nulls(Alias::new("episode_number"), Order::Asc, NullOrdering::First)
        .order_by(Alias::new("version_target_id"), Order::Asc)
        .limit(page_size)
        .offset(offset);

    let rows = WantedSqlRow::find_by_statement(backend.build(&page_stmt))
        .all(conn)
        .await?;
    let mut items: Vec<WantedItemView> = rows.into_iter().map(WantedSqlRow::into_view).collect();
    attach_wanted_poster_revs(conn, &mut items).await;
    let has_more = offset.saturating_add(items.len() as u64) < total;
    Ok(WantedPageResponse {
        items,
        total,
        page,
        page_size,
        has_more,
    })
}

impl ReadModelService {
    pub async fn wanted_missing(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let Some(allowed_types) = resolve_allowed_media_types(&filter) else {
            return Ok(empty_wanted_response(&filter));
        };
        let today = Utc::now().date_naive().format("%Y-%m-%d").to_string();
        let Some(union_stmt) = build_missing_union(&filter, &allowed_types, &today) else {
            return Ok(empty_wanted_response(&filter));
        };
        execute_wanted_page(self.db.read().conn(), union_stmt, &filter, true).await
    }

    pub async fn wanted_cutoff(
        &self,
        filter: WantedFilter,
    ) -> Result<WantedPageResponse, CoreError> {
        let Some(allowed_types) = resolve_allowed_media_types(&filter) else {
            return Ok(empty_wanted_response(&filter));
        };
        let Some(union_stmt) = build_cutoff_union(&filter, &allowed_types) else {
            return Ok(empty_wanted_response(&filter));
        };
        execute_wanted_page(self.db.read().conn(), union_stmt, &filter, false).await
    }
}

async fn attach_wanted_poster_revs(
    conn: &sea_orm::DatabaseConnection,
    items: &mut [WantedItemView],
) {
    let mut media_ids: Vec<i64> = items.iter().map(|i| i.media_item_id.as_i64()).collect();
    media_ids.sort_unstable();
    media_ids.dedup();
    if let Ok(revs) = crate::artwork::load_media_artwork_revs_conn(conn, &media_ids).await {
        for item in items {
            item.poster_rev = revs
                .get(&item.media_item_id.as_i64())
                .and_then(|r| r.poster_rev.clone());
        }
    }
}

/// Resolves the effective allowed media types for `WantedFilter`:
/// - `Some(None)` -> unrestricted (all media types)
/// - `Some(Some(vec))` -> non-empty subset
/// - `None` -> empty intersection (no item can match)
fn resolve_allowed_media_types(filter: &WantedFilter) -> Option<Option<Vec<MediaType>>> {
    let mut allowed: Option<Vec<MediaType>> = None;
    if let Some(ref list) = filter.media_types {
        if list.is_empty() {
            return None;
        }
        allowed = Some(list.clone());
    }
    if let Some(single) = filter.media_type {
        match allowed {
            Some(ref list) if !list.contains(&single) => return None,
            _ => allowed = Some(vec![single]),
        }
    }
    Some(allowed)
}

fn empty_wanted_response(filter: &WantedFilter) -> WantedPageResponse {
    let page = filter.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
    let page_size = filter.page_size.unwrap_or(50).clamp(1, 200);
    WantedPageResponse {
        items: Vec::new(),
        total: 0,
        page,
        page_size,
        has_more: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_allowed_media_types_intersects_single_and_multi_filters() {
        let empty = resolve_allowed_media_types(&WantedFilter {
            media_type: Some(MediaType::Movie),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        });
        assert!(empty.is_none());

        let empty_list = resolve_allowed_media_types(&WantedFilter {
            media_types: Some(vec![]),
            ..Default::default()
        });
        assert!(empty_list.is_none());

        let matched = resolve_allowed_media_types(&WantedFilter {
            media_type: Some(MediaType::Anime),
            media_types: Some(vec![MediaType::Series, MediaType::Anime]),
            ..Default::default()
        });
        assert_eq!(matched, Some(Some(vec![MediaType::Anime])));
    }
}
