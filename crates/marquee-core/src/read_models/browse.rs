use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::Utc;
use marquee_db::entities::{
    genres, media_item_credits, media_item_genres, media_items, version_target_tags,
    version_targets,
};
use marquee_domain::{
    GenreId, LibraryId, MediaItemId, MediaType, QualityProfileId, VersionTargetId,
    VirtualMediaType,
};
use sea_orm::sea_query::{
    Alias, Expr, Func, LikeExpr, NullOrdering, Order, Query, SelectStatement, SimpleExpr,
};
use sea_orm::{ConnectionTrait, EntityTrait, FromQueryResult, QueryOrder};

use super::types::{
    BrowseFacets, BrowseSortField, BrowseTargetCard, FacetBucket, LibraryBrowseQuery,
    LibraryBrowseResponse, ScrubberBucket, SortDirection,
};
use super::{MAX_PAGE_NUMBER, ReadModelService};
use crate::error::CoreError;

const ASCII_LETTERS: [&str; 26] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S",
    "T", "U", "V", "W", "X", "Y", "Z",
];

impl ReadModelService {
    pub async fn browse(
        &self,
        query: LibraryBrowseQuery,
    ) -> Result<LibraryBrowseResponse, CoreError> {
        let conn = self.db.read().conn();
        let backend = conn.get_database_backend();

        let vl = if let Some(vl_id) = query.virtual_library_id {
            let loaded = self.get_virtual_library(vl_id).await?;
            if !loaded.enabled {
                return Ok(empty_browse_response(&query));
            }
            Some(loaded)
        } else {
            None
        };

        // Strict AND intersection between Virtual Library rules and query filters.
        let library_ids: Option<Vec<i64>> = if let Some(lib_id) = query.library_id {
            if let Some(ref v) = vl
                && !v.rules.library_ids.is_empty()
                && !v.rules.library_ids.contains(&lib_id)
            {
                return Ok(empty_browse_response(&query));
            }
            Some(vec![lib_id.as_i64()])
        } else if let Some(ref v) = vl
            && !v.rules.library_ids.is_empty()
        {
            Some(v.rules.library_ids.iter().map(|i| i.as_i64()).collect())
        } else {
            None
        };

        let effective_monitored =
            match (query.monitored, vl.as_ref().and_then(|v| v.rules.monitored)) {
                (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
                (Some(a), _) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };

        let effective_cutoff = match (
            query.cutoff_met,
            vl.as_ref().and_then(|v| v.rules.cutoff_met),
        ) {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let effective_has_file =
            match (query.has_file, vl.as_ref().and_then(|v| v.rules.has_file)) {
                (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
                (Some(a), _) | (None, Some(a)) => Some(a),
                (None, None) => None,
            };

        let quality_profile_ids: Option<Vec<i64>> = if let Some(qp_id) = query.quality_profile_id {
            if let Some(ref v) = vl
                && !v.rules.quality_profile_ids.is_empty()
                && !v.rules.quality_profile_ids.contains(&qp_id)
            {
                return Ok(empty_browse_response(&query));
            }
            Some(vec![qp_id.as_i64()])
        } else if let Some(ref v) = vl
            && !v.rules.quality_profile_ids.is_empty()
        {
            Some(
                v.rules
                    .quality_profile_ids
                    .iter()
                    .map(|i| i.as_i64())
                    .collect(),
            )
        } else {
            None
        };

        let wanted_missing = query.wanted_missing == Some(true);
        if wanted_missing && effective_monitored == Some(false) {
            return Ok(empty_browse_response(&query));
        }

        let wanted_cutoff = query.wanted_cutoff == Some(true);
        if wanted_cutoff
            && (effective_monitored == Some(false)
                || effective_has_file == Some(false)
                || effective_cutoff == Some(true))
        {
            return Ok(empty_browse_response(&query));
        }

        let vl_media_type = vl.as_ref().and_then(|v| match v.media_type {
            VirtualMediaType::Any => None,
            VirtualMediaType::Movie => Some(MediaType::Movie),
            VirtualMediaType::Series => Some(MediaType::Series),
            VirtualMediaType::Anime => Some(MediaType::Anime),
        });
        let effective_media_type = match (query.media_type, vl_media_type) {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let query_search_lower = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_search_lower = vl
            .as_ref()
            .and_then(|v| v.rules.search.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let query_status = query
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_status = vl
            .as_ref()
            .and_then(|v| v.rules.status.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let status_filter = match (query_status, vl_status.clone()) {
            (Some(a), Some(b)) if a != b => return Ok(empty_browse_response(&query)),
            (Some(a), _) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        let res_filter = query
            .resolution
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let hdr_filter = query
            .hdr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let content_rating_filter = query
            .content_rating
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let label_filter = query
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let vl_resolutions: Vec<String> = vl
            .as_ref()
            .map(|v| {
                v.rules
                    .resolutions
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let vl_hdrs: Vec<String> = vl
            .as_ref()
            .map(|v| {
                v.rules
                    .hdr_formats
                    .iter()
                    .map(|s| s.to_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        let vl_content_ratings: Vec<String> = vl
            .as_ref()
            .map(|v| {
                v.rules
                    .content_ratings
                    .iter()
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let year_min = match (query.year_min, vl.as_ref().and_then(|v| v.rules.year_min)) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let year_max = match (query.year_max, vl.as_ref().and_then(|v| v.rules.year_max)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        if let (Some(ymin), Some(ymax)) = (year_min, year_max)
            && ymin > ymax
        {
            return Ok(empty_browse_response(&query));
        }

        let starts_with = query
            .starts_with
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());

        let filters = BrowseSqlFilters {
            library_ids,
            quality_profile_ids,
            monitored: effective_monitored,
            cutoff_met: effective_cutoff,
            has_file: effective_has_file,
            has_versions: query.has_versions,
            wanted_missing,
            wanted_cutoff,
            vl_tag_ids: vl
                .as_ref()
                .map(|v| v.rules.tag_ids.iter().map(|t| t.as_i64()).collect())
                .unwrap_or_default(),
            query_tag_id: query.tag_id.map(|t| t.as_i64()),
            vl_genre_ids: vl
                .as_ref()
                .map(|v| v.rules.genre_ids.iter().map(|g| g.as_i64()).collect())
                .unwrap_or_default(),
            query_genre_id: query.genre_id.map(|g| g.as_i64()),
            query_person_id: query.person_id.map(|p| p.as_i64()),
            vl_media_type: vl_media_type.map(|m| m.as_str()),
            effective_media_type: effective_media_type.map(|m| m.as_str()),
            vl_search: vl_search_lower,
            query_search: query_search_lower,
            vl_status,
            status_filter,
            vl_resolutions,
            res_filter,
            vl_hdrs,
            hdr_filter,
            vl_content_ratings,
            content_rating_filter,
            label_filter,
            year_min,
            year_max,
            starts_with,
        };

        let page = query.page.unwrap_or(1).clamp(1, MAX_PAGE_NUMBER);
        let page_size = query.page_size.unwrap_or(50).clamp(1, 200);
        let offset = (page - 1).saturating_mul(page_size);

        // 1. Single aggregate query for total, total_size_bytes, and missing_count.
        let mut totals_stmt = filters.base_select(BrowseFilterScope::ALL);
        {
            use sea_orm::sea_query::ExprTrait as _;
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
        }

        let (total, total_size_bytes, missing_count) = match conn
            .query_one_raw(backend.build(&totals_stmt))
            .await?
        {
            Some(row) => (
                row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                row.try_get_by_index::<i64>(1).unwrap_or(0).max(0),
                row.try_get_by_index::<i64>(2).unwrap_or(0).max(0) as u64,
            ),
            None => (0, 0, 0),
        };

        if total == 0 && !query.include_facets && !query.include_scrubber {
            return Ok(empty_browse_response(&query));
        }

        // 2. Paginated page query with SQL ORDER BY + LIMIT/OFFSET.
        let page_items: Vec<BrowseTargetCard> = if total == 0 || offset >= total {
            Vec::new()
        } else {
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

            let dir = match query.sort_dir {
                SortDirection::Asc => Order::Asc,
                SortDirection::Desc => Order::Desc,
            };
            let sort_title_lower =
                Func::lower(Expr::col((media_items::Entity, media_items::Column::SortTitle)));
            match query.sort_by {
                BrowseSortField::SortTitle => {
                    page_stmt
                        .order_by_expr(sort_title_lower.into(), dir.clone())
                        .order_by(
                            (version_targets::Entity, version_targets::Column::Id),
                            dir,
                        );
                }
                BrowseSortField::Year => {
                    let nulls = match query.sort_dir {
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
            rows.into_iter()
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
                .collect()
        };

        // 3. Disjunctive SQL facets (only when requested, typically page 1).
        let facets = if query.include_facets {
            let media_types = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: false,
                    include_status: true,
                    include_res: true,
                    include_hdr: true,
                    include_content_rating: true,
                    include_label: true,
                    include_starts_with: false,
                },
                Expr::col((media_items::Entity, media_items::Column::MediaType)),
                false,
            )
            .await?;
            let statuses = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: false,
                    include_res: true,
                    include_hdr: true,
                    include_content_rating: true,
                    include_label: true,
                    include_starts_with: false,
                },
                Expr::col((media_items::Entity, media_items::Column::Status)),
                false,
            )
            .await?;
            let resolutions = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: false,
                    include_hdr: true,
                    include_content_rating: true,
                    include_label: true,
                    include_starts_with: false,
                },
                Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                )),
                true,
            )
            .await?;
            let hdr_formats = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: true,
                    include_hdr: false,
                    include_content_rating: true,
                    include_label: true,
                    include_starts_with: false,
                },
                Expr::col((version_targets::Entity, version_targets::Column::BestHdr)),
                true,
            )
            .await?;
            let content_ratings = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: true,
                    include_hdr: true,
                    include_content_rating: false,
                    include_label: true,
                    include_starts_with: false,
                },
                Expr::col((media_items::Entity, media_items::Column::ContentRating)),
                true,
            )
            .await?;
            let labels = query_facet_buckets(
                conn,
                &filters,
                BrowseFilterScope {
                    include_media_type: true,
                    include_status: true,
                    include_res: true,
                    include_hdr: true,
                    include_content_rating: true,
                    include_label: false,
                    include_starts_with: false,
                },
                Expr::col((version_targets::Entity, version_targets::Column::Label)),
                true,
            )
            .await?;

            let mut mon_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
            {
                use sea_orm::sea_query::ExprTrait as _;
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
            }
            let (monitored_count, unmonitored_count) = match conn
                .query_one_raw(backend.build(&mon_stmt))
                .await?
            {
                Some(row) => (
                    row.try_get_by_index::<i64>(0).unwrap_or(0).max(0) as u64,
                    row.try_get_by_index::<i64>(1).unwrap_or(0).max(0) as u64,
                ),
                None => (0, 0),
            };

            Some(BrowseFacets {
                media_types,
                resolutions,
                hdr_formats,
                content_ratings,
                statuses,
                labels,
                monitored_count,
                unmonitored_count,
            })
        } else {
            None
        };

        // 4. SQL alpha scrubber (only when requested).
        let scrubber = if query.include_scrubber {
            let initial_expr = sql_sort_title_initial_expr();
            let mut scrub_stmt = filters.base_select(BrowseFilterScope::WITHOUT_STARTS_WITH);
            {
                use sea_orm::sea_query::ExprTrait as _;
                scrub_stmt
                    .expr_as(initial_expr.clone(), Alias::new("initial"))
                    .expr_as(
                        Expr::col((version_targets::Entity, version_targets::Column::Id))
                            .count()
                            .cast_as(Alias::new("BIGINT")),
                        Alias::new("cnt"),
                    )
                    .add_group_by([initial_expr]);
            }
            let rows = conn.query_all_raw(backend.build(&scrub_stmt)).await?;
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            for row in rows {
                let raw_initial: String = row.try_get_by_index(0).unwrap_or_default();
                let cnt: i64 = row.try_get_by_index(1).unwrap_or(0);
                if cnt > 0 {
                    *counts.entry(scrubber_letter(&raw_initial)).or_insert(0) += cnt as u64;
                }
            }
            Some(build_scrubber_buckets(counts, query.sort_dir))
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

#[derive(Debug, Clone, Copy)]
struct BrowseFilterScope {
    include_media_type: bool,
    include_status: bool,
    include_res: bool,
    include_hdr: bool,
    include_content_rating: bool,
    include_label: bool,
    include_starts_with: bool,
}

impl BrowseFilterScope {
    const ALL: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_content_rating: true,
        include_label: true,
        include_starts_with: true,
    };

    const WITHOUT_STARTS_WITH: Self = Self {
        include_media_type: true,
        include_status: true,
        include_res: true,
        include_hdr: true,
        include_content_rating: true,
        include_label: true,
        include_starts_with: false,
    };
}

struct BrowseSqlFilters {
    library_ids: Option<Vec<i64>>,
    quality_profile_ids: Option<Vec<i64>>,
    monitored: Option<bool>,
    cutoff_met: Option<bool>,
    has_file: Option<bool>,
    has_versions: Option<bool>,
    wanted_missing: bool,
    wanted_cutoff: bool,
    vl_tag_ids: Vec<i64>,
    query_tag_id: Option<i64>,
    vl_genre_ids: Vec<i64>,
    query_genre_id: Option<i64>,
    query_person_id: Option<i64>,
    vl_media_type: Option<&'static str>,
    effective_media_type: Option<&'static str>,
    vl_search: Option<String>,
    query_search: Option<String>,
    vl_status: Option<String>,
    status_filter: Option<String>,
    vl_resolutions: Vec<String>,
    res_filter: Option<String>,
    vl_hdrs: Vec<String>,
    hdr_filter: Option<String>,
    vl_content_ratings: Vec<String>,
    content_rating_filter: Option<String>,
    label_filter: Option<String>,
    year_min: Option<i32>,
    year_max: Option<i32>,
    starts_with: Option<String>,
}

pub(super) fn escape_like_contains(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    for ch in needle.chars() {
        match ch {
            '\0' => {}
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

/// Builds a token-wildcard LIKE pattern where runs of whitespace or common title separators
/// (`-`, `:`, `.`, `'`, `_`) become `%`, so e.g. `"super kitties"` matches `"SuperKitties"`
/// and `"spider man"` matches `"Spider-Man"`.
pub(super) fn flexible_like_pattern(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 4);
    out.push('%');
    let mut last_was_sep = true;
    for ch in needle.chars() {
        match ch {
            '\0' => {}
            '\\' | '%' => {
                out.push('\\');
                out.push(ch);
                last_was_sep = false;
            }
            c if c.is_whitespace() || matches!(c, '-' | ':' | '.' | '\'' | '’' | '_') => {
                if !last_was_sep {
                    out.push('%');
                    last_was_sep = true;
                }
            }
            c => {
                for lc in c.to_lowercase() {
                    out.push(lc);
                }
                last_was_sep = false;
            }
        }
    }
    if !out.ends_with('%') {
        out.push('%');
    }
    out
}

/// Strips whitespace and common separators so `"super kitties"` and `"superkitties"` both
/// normalize to `"superkitties"`.
pub(super) fn compact_search_needle(needle: &str) -> String {
    needle
        .chars()
        .filter(|c| {
            *c != '\0' && !c.is_whitespace() && !matches!(c, '-' | ':' | '.' | '\'' | '’' | '_')
        })
        .flat_map(char::to_lowercase)
        .collect()
}

/// Dual SQLite + PostgreSQL flexible LIKE match on a text column:
/// matches either the token-wildcard pattern (`%super%kitties%`) OR the space/hyphen-stripped
/// column against the compact needle (`%superkitties%`).
pub(super) fn sql_flexible_text_match(col_expr: SimpleExpr, needle: &str) -> SimpleExpr {
    use sea_orm::sea_query::ExprTrait as _;
    let token_pattern = flexible_like_pattern(needle);
    let compact = compact_search_needle(needle);

    let token_match = Expr::expr(Func::lower(col_expr.clone()))
        .like(LikeExpr::new(token_pattern).escape('\\'));

    if compact.is_empty() {
        return token_match;
    }

    let compact_pattern = escape_like_contains(&compact);
    let no_spaces = Func::cust(Alias::new("REPLACE"))
        .arg(Func::lower(col_expr))
        .arg(" ")
        .arg("");
    let no_hyphens = Func::cust(Alias::new("REPLACE"))
        .arg(no_spaces)
        .arg("-")
        .arg("");
    let compact_match = Expr::expr(no_hyphens).like(LikeExpr::new(compact_pattern).escape('\\'));

    token_match.or(compact_match)
}

fn sql_is_missing_expr() -> SimpleExpr {
    use sea_orm::sea_query::ExprTrait as _;
    Expr::col((version_targets::Entity, version_targets::Column::Monitored))
        .eq(true)
        .and(
            Expr::col((
                version_targets::Entity,
                version_targets::Column::MissingMonitoredCount,
            ))
            .gt(0)
            .or(
                Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                    .eq(0)
                    .and(
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::MonitoredEpisodeCount,
                        ))
                        .eq(0),
                    ),
            ),
        )
}

fn sql_sort_title_initial_expr() -> SimpleExpr {
    // Use SQL integer literals (`Expr::cust("1")`) rather than bind parameters (`Expr::val(1)`)
    // so PostgreSQL sees identical ASTs in `SELECT` and `GROUP BY` instead of `$1, $2` vs `$3, $4`.
    let trimmed = Func::cust(Alias::new("TRIM"))
        .arg(Expr::col((media_items::Entity, media_items::Column::SortTitle)));
    let first = Func::cust(Alias::new("SUBSTR"))
        .arg(trimmed)
        .arg(Expr::cust("1"))
        .arg(Expr::cust("1"));
    Func::upper(first).into()
}

impl BrowseSqlFilters {
    fn base_select(&self, scope: BrowseFilterScope) -> SelectStatement {
        use sea_orm::sea_query::ExprTrait as _;
        let mut stmt = Query::select();
        stmt.from(version_targets::Entity).inner_join(
            media_items::Entity,
            Expr::col((media_items::Entity, media_items::Column::Id))
                .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
        );

        if let Some(ref ids) = self.library_ids {
            if ids.len() == 1 {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .eq(ids[0]),
                );
            } else {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::LibraryId))
                        .is_in(ids.iter().copied()),
                );
            }
        }
        if let Some(ref ids) = self.quality_profile_ids {
            if ids.len() == 1 {
                stmt.and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::QualityProfileId,
                    ))
                    .eq(ids[0]),
                );
            } else {
                stmt.and_where(
                    Expr::col((
                        version_targets::Entity,
                        version_targets::Column::QualityProfileId,
                    ))
                    .is_in(ids.iter().copied()),
                );
            }
        }
        if let Some(m) = self.monitored {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored)).eq(m),
            );
        }
        if let Some(cm) = self.cutoff_met {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::CutoffMet)).eq(cm),
            );
        }
        if let Some(hf) = self.has_file {
            if hf {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::FileCount)).gt(0),
                );
            } else {
                stmt.and_where(
                    Expr::col((version_targets::Entity, version_targets::Column::FileCount)).eq(0),
                );
            }
        }
        if let Some(hv) = self.has_versions {
            let vt_other = Alias::new("vt_other");
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from_as(version_targets::Entity, vt_other.clone())
                .and_where(
                    Expr::col((vt_other.clone(), version_targets::Column::MediaItemId))
                        .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
                )
                .and_where(
                    Expr::col((vt_other, version_targets::Column::Id))
                        .ne(Expr::col((version_targets::Entity, version_targets::Column::Id))),
                );
            if hv {
                stmt.and_where(Expr::exists(sub));
            } else {
                stmt.and_where(Expr::exists(sub).not());
            }
        }
        if self.wanted_missing {
            stmt.and_where(sql_is_missing_expr());
        }
        if self.wanted_cutoff {
            stmt.and_where(
                Expr::col((version_targets::Entity, version_targets::Column::Monitored))
                    .eq(true)
                    .and(
                        Expr::col((version_targets::Entity, version_targets::Column::FileCount))
                            .gt(0),
                    )
                    .and(
                        Expr::col((version_targets::Entity, version_targets::Column::CutoffMet))
                            .eq(false),
                    )
                    .and(
                        Expr::col((
                            version_targets::Entity,
                            version_targets::Column::MissingMonitoredCount,
                        ))
                        .eq(0),
                    ),
            );
        }

        if !self.vl_tag_ids.is_empty() {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(version_target_tags::Entity)
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::VersionTargetId,
                    ))
                    .equals((version_targets::Entity, version_targets::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::TagId,
                    ))
                    .is_in(self.vl_tag_ids.iter().copied()),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if let Some(tid) = self.query_tag_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(version_target_tags::Entity)
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::VersionTargetId,
                    ))
                    .equals((version_targets::Entity, version_targets::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        version_target_tags::Entity,
                        version_target_tags::Column::TagId,
                    ))
                    .eq(tid),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if !self.vl_genre_ids.is_empty() {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(media_item_genres::Entity)
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::GenreId,
                    ))
                    .is_in(self.vl_genre_ids.iter().copied()),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if let Some(gid) = self.query_genre_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(media_item_genres::Entity)
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_item_genres::Entity,
                        media_item_genres::Column::GenreId,
                    ))
                    .eq(gid),
                );
            stmt.and_where(Expr::exists(sub));
        }
        if let Some(pid) = self.query_person_id {
            let mut sub = Query::select();
            sub.expr(Expr::val(1))
                .from(media_item_credits::Entity)
                .and_where(
                    Expr::col((
                        media_item_credits::Entity,
                        media_item_credits::Column::MediaItemId,
                    ))
                    .equals((media_items::Entity, media_items::Column::Id)),
                )
                .and_where(
                    Expr::col((
                        media_item_credits::Entity,
                        media_item_credits::Column::PersonId,
                    ))
                    .eq(pid),
                );
            stmt.and_where(Expr::exists(sub));
        }

        // Virtual library rules always apply (even for disjunctive facets).
        if let Some(vmt) = self.vl_media_type {
            stmt.and_where(
                Expr::col((media_items::Entity, media_items::Column::MediaType)).eq(vmt),
            );
        }
        for needle in [&self.vl_search, &self.query_search].into_iter().flatten() {
            let title_match = sql_flexible_text_match(
                Expr::col((media_items::Entity, media_items::Column::Title)),
                needle,
            );
            let sort_match = sql_flexible_text_match(
                Expr::col((media_items::Entity, media_items::Column::SortTitle)),
                needle,
            );
            stmt.and_where(title_match.or(sort_match));
        }
        if !self.vl_resolutions.is_empty() {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                ))))
                .is_in(self.vl_resolutions.iter().cloned()),
            );
        }
        if !self.vl_hdrs.is_empty() {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestHdr,
                ))))
                .is_in(self.vl_hdrs.iter().cloned()),
            );
        }
        if !self.vl_content_ratings.is_empty() {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::ContentRating,
                ))))
                .is_in(self.vl_content_ratings.iter().cloned()),
            );
        }
        if let Some(ref vst) = self.vl_status {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::Status,
                ))))
                .eq(vst.clone()),
            );
        }
        if let Some(ymin) = self.year_min {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::Year)).gte(ymin));
        }
        if let Some(ymax) = self.year_max {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::Year)).lte(ymax));
        }

        // Disjunctive query filters.
        if scope.include_media_type
            && let Some(mt) = self.effective_media_type
        {
            stmt.and_where(Expr::col((media_items::Entity, media_items::Column::MediaType)).eq(mt));
        }
        if scope.include_status
            && let Some(ref st) = self.status_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::Status,
                ))))
                .eq(st.clone()),
            );
        }
        if scope.include_res
            && let Some(ref rf) = self.res_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestResolution,
                ))))
                .eq(rf.clone()),
            );
        }
        if scope.include_hdr
            && let Some(ref hf) = self.hdr_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::BestHdr,
                ))))
                .eq(hf.clone()),
            );
        }
        if scope.include_content_rating
            && let Some(ref cr) = self.content_rating_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    media_items::Entity,
                    media_items::Column::ContentRating,
                ))))
                .eq(cr.clone()),
            );
        }
        if scope.include_label
            && let Some(ref lf) = self.label_filter
        {
            stmt.and_where(
                Expr::expr(Func::lower(Expr::col((
                    version_targets::Entity,
                    version_targets::Column::Label,
                ))))
                .eq(lf.clone()),
            );
        }

        if scope.include_starts_with
            && let Some(ref sw) = self.starts_with
        {
            let initial = sql_sort_title_initial_expr();
            if sw == "#" {
                stmt.and_where(Expr::expr(initial).is_not_in(ASCII_LETTERS));
            } else if sw.len() == 1 && sw.as_bytes()[0].is_ascii_uppercase() {
                stmt.and_where(Expr::expr(initial).eq(sw.clone()));
            } else {
                // Non-scrubber value cannot match any scrubber_letter().
                stmt.and_where(Expr::val(1).eq(0));
            }
        }

        stmt
    }
}

async fn query_facet_buckets(
    conn: &sea_orm::DatabaseConnection,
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

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::sea_query::PostgresQueryBuilder;

    #[test]
    fn scrubber_group_by_matches_select_expression_on_postgres() {
        let initial_expr = sql_sort_title_initial_expr();
        let mut stmt = Query::select();
        {
            use sea_orm::sea_query::ExprTrait as _;
            stmt.from(version_targets::Entity)
                .inner_join(
                    media_items::Entity,
                    Expr::col((media_items::Entity, media_items::Column::Id))
                        .equals((version_targets::Entity, version_targets::Column::MediaItemId)),
                )
                .expr_as(initial_expr.clone(), Alias::new("initial"))
                .expr_as(
                    Expr::col((version_targets::Entity, version_targets::Column::Id))
                        .count()
                        .cast_as(Alias::new("BIGINT")),
                    Alias::new("cnt"),
                )
                .add_group_by([initial_expr]);
        }
        let (sql, values) = stmt.build(PostgresQueryBuilder);
        assert!(
            values.0.is_empty(),
            "scrubber SELECT/GROUP BY must not introduce positional bind params: {sql}"
        );
        let expected = r#"UPPER(SUBSTR(TRIM("media_items"."sort_title"), 1, 1))"#;
        assert!(
            sql.contains(&format!(r#"SELECT {expected} AS "initial""#)),
            "unexpected SELECT SQL: {sql}"
        );
        assert!(
            sql.ends_with(&format!("GROUP BY {expected}")),
            "GROUP BY must match SELECT expression identically for PostgreSQL: {sql}"
        );
    }

    #[test]
    fn escape_like_contains_strips_nul_and_escapes_wildcards() {
        assert_eq!(escape_like_contains("100%_\\x\0"), "%100\\%\\_\\\\x%");
    }

    #[test]
    fn flexible_like_pattern_and_compact_needle_handle_compound_and_hyphenated_titles() {
        assert_eq!(flexible_like_pattern("super kitties"), "%super%kitties%");
        assert_eq!(flexible_like_pattern("Spider-Man: Home"), "%spider%man%home%");
        assert_eq!(compact_search_needle("super kitties"), "superkitties");
        assert_eq!(compact_search_needle("Spider-Man: Home"), "spidermanhome");
    }
}
