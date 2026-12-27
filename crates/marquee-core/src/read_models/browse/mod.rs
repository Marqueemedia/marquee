//! Library browse read-model orchestrator (`ReadModelService::browse` and `list_genres`).
//!
//! Owns paginated SQL browse queries, aggregate totals (`total`, `total_size_bytes`, `missing_count`),
//! and DTO projection. Does *not* own filter SQL compilation (`browse::filters`) or disjunctive
//! facet/scrubber aggregation (`browse::facets`).
//! Invariant: reads exclusively from `ReadDb` with SQLite + PostgreSQL query parity.

mod facets;
mod filters;
mod text_match;

use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{genres, media_items, version_targets};
use marquee_domain::{
    GenreId, LibraryId, MediaItemId, MediaType, QualityProfileId, VersionTargetId,
};
use sea_orm::sea_query::{Alias, Expr, Func, NullOrdering, Order};
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, FromQueryResult, QueryOrder};

use super::types::{
    BrowseFacets, BrowseSortField, BrowseTargetCard, LibraryBrowseQuery, LibraryBrowseResponse,
    SortDirection,
};
use super::{MAX_PAGE_NUMBER, ReadModelService};
use crate::error::CoreError;

use self::facets::{query_browse_facets, query_browse_scrubber};
use self::filters::{BrowseFilterScope, BrowseSqlFilters, resolve_browse_filters};
use self::text_match::sql_is_missing_expr;

pub(super) use self::text_match::{escape_like_contains, sql_flexible_text_match};

impl ReadModelService {
    /// Executes a filtered, sorted, paginated library browse query against `ReadDb`.
    ///
    /// Optionally computes disjunctive facet buckets (concurrently via `tokio::try_join!`)
    /// and alphabetical scrubber offsets when requested. Never performs DB writes.
    pub async fn browse(
        &self,
        query: LibraryBrowseQuery,
    ) -> Result<LibraryBrowseResponse, CoreError> {
        let conn = self.db.read().conn();

        let vl = if let Some(vl_id) = query.virtual_library_id {
            let row = marquee_db::entities::virtual_libraries::Entity::find_by_id(vl_id.as_i64())
                .one(conn)
                .await?
                .ok_or_else(|| {
                    CoreError::NotFound(format!("Virtual library {vl_id} not found"))
                })?;
            let loaded = crate::libraries::vl_to_view(row);
            if !loaded.enabled {
                return Ok(empty_browse_response(&query));
            }
            Some(loaded)
        } else {
            None
        };

        let Some(filters) = resolve_browse_filters(&query, vl.as_ref()) else {
            return Ok(empty_browse_response(&query));
        };

        let page = query.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
        let page_size = query.page_size.unwrap_or(50).clamp(1, 200);
        let offset = (page - 1).saturating_mul(page_size);

        // 1. Single aggregate query for total, total_size_bytes, and missing_count.
        let (total, total_size_bytes, missing_count) = query_browse_totals(conn, &filters).await?;

        if total == 0 && !query.include_facets && !query.include_scrubber {
            return Ok(empty_browse_response(&query));
        }

        // 2. Paginated page query with SQL ORDER BY + LIMIT/OFFSET.
        let page_items = if total == 0 || offset >= total {
            Vec::new()
        } else {
            query_browse_page(conn, &filters, query.sort_by, query.sort_dir, page_size, offset)
                .await?
        };

        // 3. Disjunctive SQL facets (concurrent on ReadDb pool, only when requested).
        let facets = if query.include_facets {
            Some(query_browse_facets(conn, &filters).await?)
        } else {
            None
        };

        // 4. SQL alpha scrubber (only when requested).
        let scrubber = if query.include_scrubber {
            Some(query_browse_scrubber(conn, &filters, query.sort_dir).await?)
        } else {
            None
        };

        let has_more = offset.saturating_add(page_items.len() as u64) < total;

        Ok(LibraryBrowseResponse {
            items: page_items,
            total,
            total_size_bytes,
            missing_count,
            page,
            page_size,
            has_more,
            facets,
            scrubber,
        })
    }

    pub async fn list_genres(&self) -> Result<Vec<(GenreId, String)>, CoreError> {
        let rows = genres::Entity::find()
            .order_by_asc(genres::Column::Name)
            .all(self.db.read().conn())
            .await?;
        Ok(rows
            .into_iter()
            .map(|g| (GenreId::new(g.id), g.name))
            .collect())
    }
}

async fn query_browse_totals(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
) -> Result<(u64, i64, u64), CoreError> {
    use sea_orm::sea_query::ExprTrait as _;
    let backend = conn.get_database_backend();
    let mut totals_stmt = filters.base_select(BrowseFilterScope::ALL);
    totals_stmt
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Id))
                .count()
                .cast_as(Alias::new("BIGINT")),
            Alias::new("total"),
        )
        .expr_as(
            Expr::case(
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::TotalSizeBytes,
                ))
                .gt(0),
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::TotalSizeBytes,
                )),
            )
            .finally(0)
            .sum()
            .if_null(0)
            .cast_as(Alias::new("BIGINT")),
            Alias::new("total_size_bytes"),
        )
        .expr_as(
            Expr::case(sql_is_missing_expr(), 1)
                .finally(0)
                .sum()
                .if_null(0)
                .cast_as(Alias::new("BIGINT")),
            Alias::new("missing_count"),
        );

    Ok(match conn.query_one_raw(backend.build(&totals_stmt)).await? {
        Some(row) => (
            std::cmp::max(row.try_get_by_index::<i64>(0).unwrap_or(0), 0) as u64,
            std::cmp::max(row.try_get_by_index::<i64>(1).unwrap_or(0), 0),
            std::cmp::max(row.try_get_by_index::<i64>(2).unwrap_or(0), 0) as u64,
        ),
        None => (0, 0, 0),
    })
}

async fn query_browse_page(
    conn: &DatabaseConnection,
    filters: &BrowseSqlFilters,
    sort_by: BrowseSortField,
    sort_dir: SortDirection,
    page_size: u64,
    offset: u64,
) -> Result<Vec<BrowseTargetCard>, CoreError> {
    let backend = conn.get_database_backend();
    let mut page_stmt = filters.base_select(BrowseFilterScope::ALL);
    page_stmt
        .expr_as(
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
            Expr::col((media_items::Entity, media_items::Column::SortTitle)),
            Alias::new("sort_title"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::Year)),
            Alias::new("year"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::ContentRating)),
            Alias::new("content_rating"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::TmdbRating)),
            Alias::new("tmdb_rating"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::TmdbVotes)),
            Alias::new("tmdb_votes"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::ImdbRating)),
            Alias::new("imdb_rating"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::ImdbVotes)),
            Alias::new("imdb_votes"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::Status)),
            Alias::new("status"),
        )
        .expr_as(
            Expr::col((media_items::Entity, media_items::Column::PosterUrl)),
            Alias::new("poster_url"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Label)),
            Alias::new("label"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::Monitored)),
            Alias::new("monitored"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::QualityProfileId,
            )),
            Alias::new("quality_profile_id"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::FileCount)),
            Alias::new("file_count"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::TotalSizeBytes,
            )),
            Alias::new("total_size_bytes"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::MonitoredEpisodeCount,
            )),
            Alias::new("monitored_episode_count"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::AvailableEpisodeCount,
            )),
            Alias::new("available_episode_count"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::MissingMonitoredCount,
            )),
            Alias::new("missing_monitored_count"),
        )
        .expr_as(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::BestResolution,
            )),
            Alias::new("best_resolution"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::BestHdr)),
            Alias::new("best_hdr"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)),
            Alias::new("cutoff_met"),
        )
        .expr_as(
            Expr::col((version_targets::Entity, version_targets::Column::CreatedAt)),
            Alias::new("created_at"),
        );

    let dir = match sort_dir {
        SortDirection::Asc => Order::Asc,
        SortDirection::Desc => Order::Desc,
    };
    let sort_title_lower =
        Func::lower(Expr::col((media_items::Entity, media_items::Column::SortTitle)));
    match sort_by {
        BrowseSortField::SortTitle => {
            page_stmt
                .order_by_expr(sort_title_lower.into(), dir.clone())
                .order_by(
                    (version_targets::Entity, version_targets::Column::Id),
                    dir,
                );
        }
        BrowseSortField::Year => {
            let nulls = match sort_dir {
                SortDirection::Asc => NullOrdering::First,
                SortDirection::Desc => NullOrdering::Last,
            };
            page_stmt
                .order_by_with_nulls(
                    (media_items::Entity, media_items::Column::Year),
                    dir.clone(),
                    nulls,
                )
                .order_by_expr(sort_title_lower.into(), dir.clone())
                .order_by(
                    (version_targets::Entity, version_targets::Column::Id),
                    dir,
                );
        }
        BrowseSortField::Added => {
            page_stmt
                .order_by(
                    (version_targets::Entity, version_targets::Column::CreatedAt),
                    dir.clone(),
                )
                .order_by(
                    (version_targets::Entity, version_targets::Column::Id),
                    dir,
                );
        }
        BrowseSortField::Size => {
            page_stmt
                .order_by(
                    (
                        version_targets::Entity,
                        version_targets::Column::TotalSizeBytes,
                    ),
                    dir.clone(),
                )
                .order_by(
                    (version_targets::Entity, version_targets::Column::Id),
                    dir,
                );
        }
        BrowseSortField::Rating => {
            let effective_rating = Func::coalesce([
                Expr::col((media_items::Entity, media_items::Column::ImdbRating)),
                Expr::col((media_items::Entity, media_items::Column::TmdbRating)),
            ]);
            page_stmt
                .order_by_expr_with_nulls(
                    effective_rating.into(),
                    dir.clone(),
                    NullOrdering::Last,
                )
                .order_by_expr(sort_title_lower.into(), Order::Asc)
                .order_by(
                    (version_targets::Entity, version_targets::Column::Id),
                    Order::Asc,
                );
        }
    }

    page_stmt.limit(page_size).offset(offset);

    let rows = BrowsePageRow::find_by_statement(backend.build(&page_stmt))
        .all(conn)
        .await?;
    let mut media_ids: Vec<i64> = rows.iter().map(|r| r.media_item_id).collect();
    media_ids.sort_unstable();
    media_ids.dedup();
    let revs = crate::artwork::load_media_artwork_revs_conn(conn, &media_ids)
        .await
        .unwrap_or_default();
    Ok(rows
        .into_iter()
        .map(|r| BrowseTargetCard {
            version_target_id: VersionTargetId::new(r.version_target_id),
            media_item_id: MediaItemId::new(r.media_item_id),
            library_id: LibraryId::new(r.library_id),
            media_type: MediaType::from_str(&r.media_type).unwrap_or(MediaType::Movie),
            title: r.title,
            sort_title: r.sort_title,
            year: r.year,
            content_rating: r.content_rating,
            tmdb_rating: r.tmdb_rating,
            tmdb_votes: r.tmdb_votes,
            imdb_rating: r.imdb_rating,
            imdb_votes: r.imdb_votes,
            status: r.status,
            poster_url: r.poster_url,
            poster_rev: revs.get(&r.media_item_id).and_then(|rv| rv.poster_rev.clone()),
            label: r.label,
            monitored: r.monitored,
            quality_profile_id: r.quality_profile_id.map(QualityProfileId::new),
            file_count: r.file_count,
            total_size_bytes: r.total_size_bytes,
            monitored_episode_count: r.monitored_episode_count,
            available_episode_count: r.available_episode_count,
            missing_monitored_count: r.missing_monitored_count,
            best_resolution: r.best_resolution,
            best_hdr: r.best_hdr,
            cutoff_met: r.cutoff_met,
            created_at: r.created_at.with_timezone(&Utc),
        })
        .collect())
}

fn empty_browse_response(query: &LibraryBrowseQuery) -> LibraryBrowseResponse {
    let page = query.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
    let page_size = query.page_size.unwrap_or(50).clamp(1, 200);
    LibraryBrowseResponse {
        items: Vec::new(),
        total: 0,
        total_size_bytes: 0,
        missing_count: 0,
        page,
        page_size,
        has_more: false,
        facets: query.include_facets.then(|| BrowseFacets {
            media_types: Vec::new(),
            resolutions: Vec::new(),
            hdr_formats: Vec::new(),
            content_ratings: Vec::new(),
            statuses: Vec::new(),
            labels: Vec::new(),
            monitored_count: 0,
            unmonitored_count: 0,
        }),
        scrubber: query.include_scrubber.then(Vec::new),
    }
}

#[derive(Debug, FromQueryResult)]
struct BrowsePageRow {
    version_target_id: i64,
    media_item_id: i64,
    library_id: i64,
    media_type: String,
    title: String,
    sort_title: String,
    year: Option<i32>,
    content_rating: Option<String>,
    tmdb_rating: Option<f64>,
    tmdb_votes: Option<i32>,
    imdb_rating: Option<f64>,
    imdb_votes: Option<i32>,
    status: String,
    poster_url: Option<String>,
    label: String,
    monitored: bool,
    quality_profile_id: Option<i64>,
    file_count: i32,
    total_size_bytes: i64,
    monitored_episode_count: i32,
    available_episode_count: i32,
    missing_monitored_count: i32,
    best_resolution: Option<String>,
    best_hdr: Option<String>,
    cutoff_met: bool,
    created_at: sea_orm::prelude::DateTimeWithTimeZone,
}
